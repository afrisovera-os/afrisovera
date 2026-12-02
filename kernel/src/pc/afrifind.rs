//! Opt-in `AfriFind` device lock, remote wipe, and RFC 8032 Ed25519 verification (`W17-E`).
//!
//! Strictly OFF by default (`enrolled == false`, `locked == false`). Zero network beacons and zero
//! persistent writes occur until the owner runs `afrifind enroll <ed25519-pubkey-hex64>`.

#![forbid(unsafe_code)]

use alloc::format;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const MAGIC: &[u8; 5] = b"AFND1";
const REC_LEN: usize = 5 + 1 + 8 + 32; // MAGIC + flags + nonce_le + pubkey32
const UEFI_VAR: &[u8] = b"AfriFind";
const VFS_FILE: &str = "afrifind.dat";

static ENROLLED: AtomicBool = AtomicBool::new(false);
static LOCKED: AtomicBool = AtomicBool::new(false);
static NONCE: AtomicU64 = AtomicU64::new(0);
static PUBKEY_HI: [AtomicU64; 4] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];
static LOADED: AtomicBool = AtomicBool::new(false);

fn get_pubkey() -> [u8; 32] {
    let mut out = [0u8; 32];
    for i in 0..4 {
        let v = PUBKEY_HI[i].load(Ordering::Relaxed).to_le_bytes();
        out[i * 8..(i + 1) * 8].copy_from_slice(&v);
    }
    out
}

fn set_pubkey(pk: &[u8; 32]) {
    for i in 0..4 {
        let mut v = [0u8; 8];
        v.copy_from_slice(&pk[i * 8..(i + 1) * 8]);
        PUBKEY_HI[i].store(u64::from_le_bytes(v), Ordering::Relaxed);
    }
}

fn decode_hex<const N: usize>(s: &str, out: &mut [u8; N]) -> bool {
    let b = s.as_bytes();
    if b.len() != N * 2 {
        return false;
    }
    let hex_v = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    for i in 0..N {
        let (Some(hi), Some(lo)) = (hex_v(b[i * 2]), hex_v(b[i * 2 + 1])) else {
            return false;
        };
        out[i] = (hi << 4) | lo;
    }
    true
}

fn encode_hex32(bytes: &[u8; 32]) -> [u8; 64] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0u8; 64];
    for (i, &b) in bytes.iter().enumerate() {
        out[i * 2] = HEX[(b >> 4) as usize];
        out[i * 2 + 1] = HEX[(b & 15) as usize];
    }
    out
}

/// Hardware-bound device fingerprint computed from boot MAC and stable platform tag.
pub fn device_fp() -> [u8; 32] {
    let mac = crate::afrivpn::factory_or_current_mac();
    let mut inp = Vec::with_capacity(32);
    inp.extend_from_slice(b"AFRIFIND-HW-V1:");
    inp.extend_from_slice(&mac);
    crate::sha256::digest(&inp)
}

fn load_once() {
    if LOADED.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut raw = [0u8; 64];
    let n = match crate::uefi::get_ours(UEFI_VAR, &mut raw) {
        Ok(k) if k >= REC_LEN => k,
        _ => match crate::vfs::read_full(VFS_FILE) {
            Some(b) if b.len() >= REC_LEN => {
                raw[..REC_LEN].copy_from_slice(&b[..REC_LEN]);
                REC_LEN
            }
            _ => return,
        },
    };
    if n < REC_LEN || &raw[..5] != MAGIC {
        return;
    }
    let flags = raw[5];
    let mut n8 = [0u8; 8];
    n8.copy_from_slice(&raw[6..14]);
    let mut pk = [0u8; 32];
    pk.copy_from_slice(&raw[14..46]);
    ENROLLED.store((flags & 1) != 0, Ordering::Release);
    LOCKED.store((flags & 2) != 0, Ordering::Release);
    NONCE.store(u64::from_le_bytes(n8), Ordering::Release);
    set_pubkey(&pk);
}

fn persist() {
    let mut buf = [0u8; REC_LEN];
    buf[..5].copy_from_slice(MAGIC);
    let flags = (u8::from(ENROLLED.load(Ordering::Acquire)))
        | (u8::from(LOCKED.load(Ordering::Acquire)) << 1);
    buf[5] = flags;
    buf[6..14].copy_from_slice(&NONCE.load(Ordering::Acquire).to_le_bytes());
    buf[14..46].copy_from_slice(&get_pubkey());
    let _ = crate::uefi::set_ours(UEFI_VAR, &buf);
    let _ = crate::vfs::write_full(VFS_FILE, &buf);
}

pub fn is_enrolled() -> bool {
    load_once();
    ENROLLED.load(Ordering::Acquire)
}

pub fn is_locked() -> bool {
    load_once();
    LOCKED.load(Ordering::Acquire)
}

fn verify_signed_cmd(kind: &str, sig_hex: &str) -> bool {
    load_once();
    if !ENROLLED.load(Ordering::Acquire) {
        return false;
    }
    let mut sig = [0u8; 64];
    if !decode_hex(sig_hex.trim(), &mut sig) {
        return false;
    }
    let pk = get_pubkey();
    let fp = encode_hex32(&device_fp());
    let fp_s = core::str::from_utf8(&fp).unwrap_or("");
    let nonce = NONCE.load(Ordering::Acquire);
    let msg = format!("AFRIFIND-{}:{}:{}", kind, fp_s, nonce);
    if !crate::ed25519::verify(&pk, msg.as_bytes(), &sig) {
        return false;
    }
    let Some(next) = nonce.checked_add(1) else {
        return false;
    };
    NONCE.store(next, Ordering::Release);
    true
}

fn selftest() {
    let mut pass = 0u32;
    let mut total = 0u32;
    let mut chk = |name: &str, ok: bool| {
        total += 1;
        if ok {
            pass += 1;
        } else {
            crate::kprintln!("  [afrifind selftest] FAIL: {}", name);
        }
    };

    // Default state must be OFF until enrolled.
    chk("default-off-when-unenrolled", ENROLLED.load(Ordering::Relaxed) || !is_locked());

    // RFC 8032 Vector 1 (empty message) sanity verify + flipped bit must reject.
    let mut rfc_pk = [0u8; 32];
    let mut rfc_sig = [0u8; 64];
    let hex_ok = decode_hex(
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        &mut rfc_pk,
    ) && decode_hex(
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        &mut rfc_sig,
    );
    chk("ed25519-kat-accept", hex_ok && crate::ed25519::verify(&rfc_pk, b"", &rfc_sig));
    rfc_sig[0] ^= 0x01;
    chk("ed25519-kat-bad-sig-reject", !crate::ed25519::verify(&rfc_pk, b"bad", &rfc_sig));

    let fp = encode_hex32(&device_fp());
    chk("fingerprint-nonempty", fp != [b'0'; 64]);
    crate::kprintln!("[afrifind] selftest: {}/{} PASS", pass, total);
}

pub fn cmd(args: &str) {
    load_once();
    let args = args.trim();
    let (sub, rest) = match args.find(' ') {
        Some(i) => (args[..i].trim(), args[i + 1..].trim()),
        None => (args, ""),
    };
    let fp = encode_hex32(&device_fp());
    let fp_s = core::str::from_utf8(&fp).unwrap_or("");
    match sub {
        "" | "status" => {
            crate::kprintln!(
                "[afrifind] enrolled={} locked={} nonce={} fp={}",
                is_enrolled(),
                is_locked(),
                NONCE.load(Ordering::Acquire),
                fp_s
            );
        }
        "locate" => {
            let ip = crate::virtio::dhcp_ip();
            crate::kprintln!(
                "[afrifind] locate enrolled={} locked={} fp={} ip={}.{}.{}.{}",
                is_enrolled(),
                is_locked(),
                fp_s,
                ip[0], ip[1], ip[2], ip[3]
            );
        }
        "enroll" => {
            if is_locked() || is_enrolled() {
                crate::kprintln!("[afrifind] enroll refused: already enrolled or locked");
                return;
            }
            let mut pk = [0u8; 32];
            if !decode_hex(rest, &mut pk) {
                crate::kprintln!("usage: afrifind enroll <ed25519-pubkey-hex64>");
                return;
            }
            set_pubkey(&pk);
            ENROLLED.store(true, Ordering::Release);
            LOCKED.store(false, Ordering::Release);
            persist();
            crate::desk::notify_afrifind_changed();
            crate::kprintln!("[afrifind] enrolled=true fp={} nonce={}", fp_s, NONCE.load(Ordering::Acquire));
        }
        "off" => {
            if is_locked() {
                crate::kprintln!("[afrifind] off refused while device is locked (unlock with signed command first)");
                return;
            }
            ENROLLED.store(false, Ordering::Release);
            LOCKED.store(false, Ordering::Release);
            set_pubkey(&[0u8; 32]);
            persist();
            crate::kprintln!("[afrifind] enrolled=false");
        }
        "lock" => {
            if !is_enrolled() {
                crate::kprintln!("[afrifind] lock refused: opt-in enrollment required first (`afrifind enroll <pk>`)");
                return;
            }
            LOCKED.store(true, Ordering::Release);
            persist();
            crate::desk::notify_afrifind_changed();
            crate::kprintln!("[afrifind] locked=true nonce={}", NONCE.load(Ordering::Acquire));
        }
        "unlock" => {
            if verify_signed_cmd("UNLOCK", rest) {
                LOCKED.store(false, Ordering::Release);
                persist();
                crate::desk::notify_afrifind_changed();
                crate::kprintln!("[afrifind] locked=false nonce={}", NONCE.load(Ordering::Acquire));
            } else {
                crate::kprintln!("[afrifind] unlock refused: invalid signature");
            }
        }
        "wipe" => {
            if verify_signed_cmd("WIPE", rest) {
                LOCKED.store(true, Ordering::Release);
                persist();
                let purged = crate::proc::wipe_all_vault_pages();
                crate::afrivpn::wipe_secrets();
                crate::wifinet::wipe_saved();
                crate::desk::wipe_kazi();
                if crate::virtio::blk_present() {
                    let _ = crate::vfs::sync_to_disk();
                }
                crate::desk::notify_afrifind_changed();
                crate::kprintln!(
                    "[afrifind] wipe=ok purged_vault={} locked=true nonce={}",
                    purged,
                    NONCE.load(Ordering::Acquire)
                );
            } else {
                crate::kprintln!("[afrifind] wipe refused: invalid signature");
            }
        }
        "selftest" => selftest(),
        _ => crate::kprintln!("afrifind: usage: afrifind status | locate | enroll <pk64> | off | lock | unlock <sig128> | wipe <sig128> | selftest"),
    }
}
