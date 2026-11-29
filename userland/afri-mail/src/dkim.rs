//! RFC 8463 `ed25519-sha256` DKIM signing and strict verification (`ADR 0007` confined).

use afri_mail_proto::{
    build_dkim_signing_input, format_dkim_header_line, parse_rfc5322_headers, prepare_dkim_verify,
};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use zeroize::Zeroizing;

pub fn dkim_pubkey_from_seed(seed: &Zeroizing<[u8; 32]>) -> [u8; 32] {
    let sk = SigningKey::from_bytes(seed);
    sk.verifying_key().to_bytes()
}

/// Sign `msg` (RFC 5322 bytes) with RFC 8463 `ed25519-sha256`, emitting the complete
/// `DKIM-Signature: ...\r\n` header line into `out_line`.
pub fn sign_message_dkim(
    seed: &Zeroizing<[u8; 32]>,
    domain: &[u8],
    selector: &[u8],
    msg: &[u8],
    sign_scratch: &mut [u8],
    out_line: &mut [u8],
) -> Option<usize> {
    let parsed = parse_rfc5322_headers(msg).ok()?;
    let mut hdr_buf = [0u8; 2048];
    let (hdr_len, sign_len) =
        build_dkim_signing_input(&parsed, domain, selector, &mut hdr_buf, sign_scratch)?;
    let sk = SigningKey::from_bytes(seed);
    let sig = sk.sign(&sign_scratch[..sign_len]);
    format_dkim_header_line(&hdr_buf[..hdr_len], &sig.to_bytes(), out_line)
}

/// Verify an incoming RFC 8463 `ed25519-sha256` `DKIM-Signature` strictly using `verify_strict`.
pub fn verify_message_dkim(pubkey: &[u8; 32], msg: &[u8], sign_scratch: &mut [u8]) -> bool {
    let Ok(v) = prepare_dkim_verify(msg, sign_scratch) else {
        return false;
    };
    let Ok(vk) = VerifyingKey::from_bytes(pubkey) else {
        return false;
    };
    let sig = Signature::from_bytes(&v.sig);
    vk.verify_strict(&sign_scratch[..v.sign_input_len], &sig).is_ok()
}
