//! Deterministic `afri-dns` / BIND zone snippet generator for Sovereign Mail & Cloudflare split-DNS.
//! Pure `#![no_std]` `#![forbid(unsafe_code)]`, zero external crates.

use crate::util::{b64_encode, is_valid_hostname, push_bytes, push_u64_dec};

fn push_ipv4(out: &mut [u8], pos: &mut usize, ip: [u8; 4]) -> Option<()> {
    for i in 0..4 {
        if i > 0 {
            push_bytes(out, pos, b".")?;
        }
        push_u64_dec(out, pos, ip[i] as u64)?;
    }
    Some(())
}

/// Emit BIND / `afri-dns` zone records (`MX`, `SPF`, RFC 8463 `ed25519` `DKIM`, `DMARC`,
/// and `mail.<domain>` `A` record, with optional apex `A` omitted in Cloudflare split-DNS mode).
pub fn format_mail_dns_zone(
    domain: &[u8],
    mail_host: &[u8],
    mail_ipv4: [u8; 4],
    selector: &[u8],
    ed25519_pk: &[u8; 32],
    include_web_a: bool,
    web_ipv4: [u8; 4],
    out: &mut [u8],
) -> Option<usize> {
    if !is_valid_hostname(domain) || !is_valid_hostname(mail_host) || !is_valid_hostname(selector) {
        return None;
    }
    if selector.len() > 63 || selector.contains(&b'.') {
        return None;
    }
    let mut pk_b64 = [0u8; 64];
    let pk_len = b64_encode(ed25519_pk, &mut pk_b64)?;

    let mut pos = 0usize;
    if include_web_a {
        push_bytes(out, &mut pos, domain)?;
        push_bytes(out, &mut pos, b". 300 IN A ")?;
        push_ipv4(out, &mut pos, web_ipv4)?;
        push_bytes(out, &mut pos, b"\n")?;
    }
    push_bytes(out, &mut pos, mail_host)?;
    push_bytes(out, &mut pos, b". 300 IN A ")?;
    push_ipv4(out, &mut pos, mail_ipv4)?;
    push_bytes(out, &mut pos, b"\n")?;

    push_bytes(out, &mut pos, domain)?;
    push_bytes(out, &mut pos, b". 300 IN MX 10 ")?;
    push_bytes(out, &mut pos, mail_host)?;
    push_bytes(out, &mut pos, b".\n")?;

    push_bytes(out, &mut pos, domain)?;
    push_bytes(out, &mut pos, b". 300 IN TXT \"v=spf1 mx ip4:")?;
    push_ipv4(out, &mut pos, mail_ipv4)?;
    push_bytes(out, &mut pos, b" -all\"\n")?;

    push_bytes(out, &mut pos, selector)?;
    push_bytes(out, &mut pos, b"._domainkey.")?;
    push_bytes(out, &mut pos, domain)?;
    push_bytes(out, &mut pos, b". 300 IN TXT \"v=DKIM1; k=ed25519; p=")?;
    push_bytes(out, &mut pos, &pk_b64[..pk_len])?;
    push_bytes(out, &mut pos, b"\"\n")?;

    push_bytes(out, &mut pos, b"_dmarc.")?;
    push_bytes(out, &mut pos, domain)?;
    push_bytes(out, &mut pos, b". 300 IN TXT \"v=DMARC1; p=quarantine; rua=mailto:postmaster@")?;
    push_bytes(out, &mut pos, domain)?;
    push_bytes(out, &mut pos, b"\"\n")?;

    Some(pos)
}
