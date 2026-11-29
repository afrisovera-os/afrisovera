//! Bounded RFC 5322 header parser, RFC 6376 `relaxed/simple` canonicalizer,
//! RFC 8463 `ed25519-sha256` DKIM formatter/verifier helper, and SASL `AUTH PLAIN` decoder.
//! Pure `#![no_std]` `#![forbid(unsafe_code)]`, zero external crates.

use crate::util::{b64_decode, b64_encode, is_valid_hostname, push_bytes, Sha256};

pub const MAX_RFC5322_HEADERS: usize = 64;
pub const MAX_RFC5322_HEADER_BYTES: usize = 16 * 1024;
pub const MAX_DKIM_INPUT_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderErr {
    TooManyHeaders,
    HeaderTooBig,
    BadLineEnding,
    MalformedHeader,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawHeader<'a> {
    pub name: &'a [u8],
    pub value: &'a [u8],
}

#[derive(Clone, Copy, Debug)]
pub struct ParsedEmail<'a> {
    pub headers: [RawHeader<'a>; MAX_RFC5322_HEADERS],
    pub header_count: usize,
    pub body: &'a [u8],
    pub from: Option<&'a [u8]>,
    pub to: Option<&'a [u8]>,
    pub subject: Option<&'a [u8]>,
    pub date: Option<&'a [u8]>,
    pub message_id: Option<&'a [u8]>,
    pub dkim_sig: Option<&'a [u8]>,
}

impl<'a> ParsedEmail<'a> {
    pub fn header_slice(&self) -> &[RawHeader<'a>] {
        &self.headers[..self.header_count]
    }
}

/// Parse bounded RFC 5322 headers (`<= 64` headers, `<= 16 KiB` header block).
/// Rejects bare `\r`, bare `\n`, and NUL (`0x00`) bytes anywhere in the header block.
pub fn parse_rfc5322_headers(msg: &[u8]) -> Result<ParsedEmail<'_>, HeaderErr> {
    let scan_end = msg.len().min(MAX_RFC5322_HEADER_BYTES);
    let mut hdr_end = None;
    let mut i = 0usize;
    while i < scan_end {
        match msg[i] {
            0x00 | b'\n' => return Err(HeaderErr::BadLineEnding),
            b'\r' => {
                if i + 1 >= scan_end || msg[i + 1] != b'\n' {
                    return Err(HeaderErr::BadLineEnding);
                }
                if i == 0 {
                    hdr_end = Some((0, 2));
                    break;
                }
                if i + 3 < scan_end && msg[i + 2] == b'\r' && msg[i + 3] == b'\n' {
                    hdr_end = Some((i + 2, i + 4));
                    break;
                }
                i += 2;
            }
            _ => i += 1,
        }
    }
    let (hdr_bytes_end, body_start) = match hdr_end {
        Some(pair) => pair,
        None => {
            if msg.len() > MAX_RFC5322_HEADER_BYTES {
                return Err(HeaderErr::HeaderTooBig);
            }
            (msg.len(), msg.len())
        }
    };
    let hdr_block = &msg[..hdr_bytes_end];
    let body = &msg[body_start..];

    let mut headers = [RawHeader { name: b"", value: b"" }; MAX_RFC5322_HEADERS];
    let mut header_count = 0usize;
    let mut cur_start: Option<usize> = None;
    let mut cur_colon: Option<usize> = None;

    let mut pos = 0usize;
    while pos < hdr_block.len() {
        let rel_cr = hdr_block[pos..].iter().position(|&b| b == b'\r').unwrap_or(hdr_block.len() - pos);
        let line_end = pos + rel_cr;
        let next_pos = if line_end + 1 < hdr_block.len() { line_end + 2 } else { line_end };
        let line = &hdr_block[pos..line_end];
        if !line.is_empty() && (line[0] == b' ' || line[0] == b'\t') {
            if cur_start.is_none() {
                return Err(HeaderErr::MalformedHeader);
            }
        } else {
            if let (Some(st), Some(col)) = (cur_start, cur_colon) {
                if header_count >= MAX_RFC5322_HEADERS {
                    return Err(HeaderErr::TooManyHeaders);
                }
                headers[header_count] = RawHeader {
                    name: &hdr_block[st..col],
                    value: &hdr_block[col + 1..pos.saturating_sub(2)],
                };
                header_count += 1;
            }
            if line.is_empty() {
                cur_start = None;
                cur_colon = None;
                break;
            }
            let Some(col) = line.iter().position(|&b| b == b':') else {
                return Err(HeaderErr::MalformedHeader);
            };
            if col == 0 || !line[..col].iter().all(|&b| (0x21..=0x7E).contains(&b) && b != b':') {
                return Err(HeaderErr::MalformedHeader);
            }
            cur_start = Some(pos);
            cur_colon = Some(pos + col);
        }
        pos = next_pos;
    }
    if let (Some(st), Some(col)) = (cur_start, cur_colon) {
        if header_count >= MAX_RFC5322_HEADERS {
            return Err(HeaderErr::TooManyHeaders);
        }
        let end = hdr_block.len().saturating_sub(if hdr_block.ends_with(b"\r\n") { 2 } else { 0 });
        if end > col {
            headers[header_count] = RawHeader { name: &hdr_block[st..col], value: &hdr_block[col + 1..end] };
            header_count += 1;
        }
    }

    let mut out = ParsedEmail {
        headers,
        header_count,
        body,
        from: None,
        to: None,
        subject: None,
        date: None,
        message_id: None,
        dkim_sig: None,
    };
    for h in &out.headers[..out.header_count] {
        if out.from.is_none() && h.name.eq_ignore_ascii_case(b"From") {
            out.from = Some(h.value);
        } else if out.to.is_none() && h.name.eq_ignore_ascii_case(b"To") {
            out.to = Some(h.value);
        } else if out.subject.is_none() && h.name.eq_ignore_ascii_case(b"Subject") {
            out.subject = Some(h.value);
        } else if out.date.is_none() && h.name.eq_ignore_ascii_case(b"Date") {
            out.date = Some(h.value);
        } else if out.message_id.is_none() && h.name.eq_ignore_ascii_case(b"Message-ID") {
            out.message_id = Some(h.value);
        } else if out.dkim_sig.is_none() && h.name.eq_ignore_ascii_case(b"DKIM-Signature") {
            out.dkim_sig = Some(h.value);
        }
    }
    Ok(out)
}

/// RFC 6376 §3.4.2 relaxed header canonicalization (`name:collapsed_value\r\n`).
pub fn canonicalize_header_relaxed(name: &[u8], raw_val: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut pos = 0usize;
    for &b in name {
        if pos >= out.len() {
            return None;
        }
        out[pos] = b.to_ascii_lowercase();
        pos += 1;
    }
    push_bytes(out, &mut pos, b":")?;

    let mut in_wsp = true; // strips leading WSP
    let mut emitted_non_wsp = false;
    for &b in raw_val {
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            in_wsp = true;
        } else {
            if in_wsp && emitted_non_wsp {
                push_bytes(out, &mut pos, b" ")?;
            }
            push_bytes(out, &mut pos, &[b])?;
            in_wsp = false;
            emitted_non_wsp = true;
        }
    }
    push_bytes(out, &mut pos, b"\r\n")?;
    Some(pos)
}

/// RFC 6376 §3.4.3 `simple` body canonicalization + SHA-256 (`bh=`).
pub fn dkim_simple_body_hash(body: &[u8]) -> [u8; 32] {
    let mut end = body.len();
    while end >= 2 && body[end - 2] == b'\r' && body[end - 1] == b'\n' {
        end -= 2;
    }
    let mut h = Sha256::new();
    if end == 0 {
        h.update(b"\r\n");
    } else {
        h.update(&body[..end]);
        h.update(b"\r\n");
    }
    h.finalize()
}

/// Build the canonical DKIM signing input (signed headers + `dkim-signature:...b=`) and emit the
/// unsigned `DKIM-Signature` header value (ending with `b=`) into `hdr_out`.
pub fn build_dkim_signing_input(
    parsed: &ParsedEmail<'_>,
    domain: &[u8],
    selector: &[u8],
    hdr_out: &mut [u8],
    sign_in_out: &mut [u8],
) -> Option<(usize, usize)> {
    if !is_valid_hostname(domain) || !is_valid_hostname(selector) {
        return None;
    }
    let bh = dkim_simple_body_hash(parsed.body);
    let mut bh_b64 = [0u8; 64];
    let bh_len = b64_encode(&bh, &mut bh_b64)?;

    let mut sign_pos = 0usize;
    let mut h_list = [0u8; 128];
    let mut h_pos = 0usize;
    let mut has_from = false;

    for target in [b"From".as_slice(), b"To", b"Subject", b"Date", b"Message-ID"] {
        for hdr in parsed.header_slice().iter().rev() {
            if hdr.name.eq_ignore_ascii_case(target) {
                if target.eq_ignore_ascii_case(b"From") {
                    has_from = true;
                }
                if h_pos > 0 {
                    push_bytes(&mut h_list, &mut h_pos, b":")?;
                }
                for &c in target {
                    push_bytes(&mut h_list, &mut h_pos, &[c.to_ascii_lowercase()])?;
                }
                let n = canonicalize_header_relaxed(hdr.name, hdr.value, &mut sign_in_out[sign_pos..])?;
                sign_pos += n;
                break;
            }
        }
    }
    if !has_from {
        return None;
    }

    let mut hdr_pos = 0usize;
    push_bytes(hdr_out, &mut hdr_pos, b"v=1; a=ed25519-sha256; c=relaxed/simple; d=")?;
    push_bytes(hdr_out, &mut hdr_pos, domain)?;
    push_bytes(hdr_out, &mut hdr_pos, b"; s=")?;
    push_bytes(hdr_out, &mut hdr_pos, selector)?;
    push_bytes(hdr_out, &mut hdr_pos, b"; h=")?;
    push_bytes(hdr_out, &mut hdr_pos, &h_list[..h_pos])?;
    push_bytes(hdr_out, &mut hdr_pos, b"; bh=")?;
    push_bytes(hdr_out, &mut hdr_pos, &bh_b64[..bh_len])?;
    push_bytes(hdr_out, &mut hdr_pos, b"; b=")?;

    let n = canonicalize_header_relaxed(
        b"DKIM-Signature",
        &hdr_out[..hdr_pos],
        &mut sign_in_out[sign_pos..],
    )?;
    // RFC 6376 §3.7: canonicalized DKIM-Signature header omits trailing CRLF.
    if n < 2 {
        return None;
    }
    sign_pos += n - 2;
    Some((hdr_pos, sign_pos))
}

/// Complete an unsigned `DKIM-Signature` value by appending the base64 Ed25519 signature and `\r\n`.
pub fn format_dkim_header_line(
    unsigned_hdr_val: &[u8],
    ed25519_sig: &[u8; 64],
    out: &mut [u8],
) -> Option<usize> {
    let mut pos = 0usize;
    push_bytes(out, &mut pos, b"DKIM-Signature: ")?;
    push_bytes(out, &mut pos, unsigned_hdr_val)?;
    let mut sig_b64 = [0u8; 96];
    let slen = b64_encode(ed25519_sig, &mut sig_b64)?;
    push_bytes(out, &mut pos, &sig_b64[..slen])?;
    push_bytes(out, &mut pos, b"\r\n")?;
    Some(pos)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DkimErr {
    MissingSignature,
    BadHeader,
    UnsupportedAlg,
    UnsupportedCanon,
    BodyHashMismatch,
    MalformedTag,
    InputTooBig,
}

#[derive(Clone, Copy, Debug)]
pub struct DkimVerifyInput {
    pub domain: [u8; 253],
    pub domain_len: usize,
    pub selector: [u8; 63],
    pub selector_len: usize,
    pub sig: [u8; 64],
    pub sign_input_len: usize,
}

fn trim_fws(mut b: &[u8]) -> &[u8] {
    while let Some(&c) = b.first() {
        if matches!(c, b' ' | b'\t' | b'\r' | b'\n') {
            b = &b[1..];
        } else {
            break;
        }
    }
    while let Some(&c) = b.last() {
        if matches!(c, b' ' | b'\t' | b'\r' | b'\n') {
            b = &b[..b.len() - 1];
        } else {
            break;
        }
    }
    b
}

/// Parse `DKIM-Signature` (`v=1; a=ed25519-sha256; c=relaxed/simple`), verify `bh=`, and emit
/// the canonical Ed25519 verification message into `sign_in_out`.
pub fn prepare_dkim_verify(
    msg: &[u8],
    sign_in_out: &mut [u8],
) -> Result<DkimVerifyInput, DkimErr> {
    let parsed = parse_rfc5322_headers(msg).map_err(|_| DkimErr::BadHeader)?;
    let raw_dkim = parsed.dkim_sig.ok_or(DkimErr::MissingSignature)?;

    let mut ver_ok = false;
    let mut alg_ok = false;
    let mut canon_ok = false;
    let mut dom: Option<&[u8]> = None;
    let mut sel: Option<&[u8]> = None;
    let mut h_tag: Option<&[u8]> = None;
    let mut bh_tag: Option<&[u8]> = None;
    let mut b_tag: Option<&[u8]> = None;
    let mut b_range: Option<(usize, usize)> = None;

    let base_ptr = raw_dkim.as_ptr() as usize;
    for part in raw_dkim.split(|&c| c == b';') {
        let p = trim_fws(part);
        if p.is_empty() {
            continue;
        }
        let Some(eq) = p.iter().position(|&c| c == b'=') else {
            return Err(DkimErr::MalformedTag);
        };
        let k = trim_fws(&p[..eq]);
        let v = trim_fws(&p[eq + 1..]);
        match k {
            b"v" => {
                if v != b"1" {
                    return Err(DkimErr::MalformedTag);
                }
                ver_ok = true;
            }
            b"a" => {
                if !v.eq_ignore_ascii_case(b"ed25519-sha256") {
                    return Err(DkimErr::UnsupportedAlg);
                }
                alg_ok = true;
            }
            b"c" => {
                if !v.eq_ignore_ascii_case(b"relaxed/simple") {
                    return Err(DkimErr::UnsupportedCanon);
                }
                canon_ok = true;
            }
            b"d" => dom = Some(v),
            b"s" => sel = Some(v),
            b"h" => h_tag = Some(v),
            b"bh" => bh_tag = Some(v),
            b"b" => {
                b_tag = Some(v);
                let start = v.as_ptr() as usize - base_ptr;
                b_range = Some((start, start + v.len()));
            }
            _ => {}
        }
    }

    if !ver_ok || !alg_ok || !canon_ok {
        return Err(DkimErr::UnsupportedAlg);
    }
    let dom = dom.filter(|d| is_valid_hostname(d)).ok_or(DkimErr::MalformedTag)?;
    let sel = sel.filter(|s| s.len() <= 63 && is_valid_hostname(s)).ok_or(DkimErr::MalformedTag)?;
    let h_tag = h_tag.ok_or(DkimErr::MalformedTag)?;
    let bh_tag = bh_tag.ok_or(DkimErr::MalformedTag)?;
    let b_tag = b_tag.ok_or(DkimErr::MalformedTag)?;
    let (b_start, b_end) = b_range.ok_or(DkimErr::MalformedTag)?;

    let mut bh_dec = [0u8; 48];
    if b64_decode(bh_tag, &mut bh_dec, true) != Some(32) {
        return Err(DkimErr::MalformedTag);
    }
    let actual_bh = dkim_simple_body_hash(parsed.body);
    let mut bh_diff = 0u8;
    for i in 0..32 {
        bh_diff |= bh_dec[i] ^ actual_bh[i];
    }
    if bh_diff != 0 {
        return Err(DkimErr::BodyHashMismatch);
    }

    let mut sig = [0u8; 64];
    if b64_decode(b_tag, &mut sig, true) != Some(64) {
        return Err(DkimErr::MalformedTag);
    }

    let mut sign_pos = 0usize;
    let mut used = [false; MAX_RFC5322_HEADERS];
    let mut signed_from = false;
    for hname_raw in h_tag.split(|&c| c == b':') {
        let hname = trim_fws(hname_raw);
        if hname.is_empty() {
            return Err(DkimErr::MalformedTag);
        }
        if hname.eq_ignore_ascii_case(b"From") {
            signed_from = true;
        }
        for idx in (0..parsed.header_count).rev() {
            if !used[idx] && parsed.headers[idx].name.eq_ignore_ascii_case(hname) {
                used[idx] = true;
                let n = canonicalize_header_relaxed(
                    parsed.headers[idx].name,
                    parsed.headers[idx].value,
                    &mut sign_in_out[sign_pos..],
                )
                .ok_or(DkimErr::InputTooBig)?;
                sign_pos += n;
                break;
            }
        }
    }
    if !signed_from {
        return Err(DkimErr::MalformedTag);
    }

    if raw_dkim.len() > 2048 {
        return Err(DkimErr::InputTooBig);
    }
    let mut stripped_dkim = [0u8; 2048];
    stripped_dkim[..b_start].copy_from_slice(&raw_dkim[..b_start]);
    let tail = &raw_dkim[b_end..];
    stripped_dkim[b_start..b_start + tail.len()].copy_from_slice(tail);
    let stripped_len = b_start + tail.len();
    let n = canonicalize_header_relaxed(
        b"DKIM-Signature",
        &stripped_dkim[..stripped_len],
        &mut sign_in_out[sign_pos..],
    )
    .ok_or(DkimErr::InputTooBig)?;
    if n < 2 {
        return Err(DkimErr::MalformedTag);
    }
    sign_pos += n - 2;

    let mut domain = [0u8; 253];
    domain[..dom.len()].copy_from_slice(dom);
    let mut selector = [0u8; 63];
    selector[..sel.len()].copy_from_slice(sel);
    Ok(DkimVerifyInput {
        domain,
        domain_len: dom.len(),
        selector,
        selector_len: sel.len(),
        sig,
        sign_input_len: sign_pos,
    })
}

/// Decode SASL `AUTH PLAIN` (`[authzid]\0authcid\0passwd`) strictly into caller buffers.
/// Wipes temporary stack buffers before returning.
pub fn decode_auth_plain(b64: &[u8], user_out: &mut [u8], pass_out: &mut [u8]) -> Option<(usize, usize)> {
    let mut raw = [0u8; 256];
    let res = (|| {
        let n = b64_decode(b64, &mut raw, false)?;
        let z1 = raw[..n].iter().position(|&b| b == 0)?;
        let rest = &raw[z1 + 1..n];
        let z2 = rest.iter().position(|&b| b == 0)?;
        let user = &rest[..z2];
        let pass = &rest[z2 + 1..];
        if user.is_empty()
            || pass.is_empty()
            || pass.contains(&0)
            || user.len() > user_out.len()
            || pass.len() > pass_out.len()
        {
            return None;
        }
        user_out[..user.len()].copy_from_slice(user);
        pass_out[..pass.len()].copy_from_slice(pass);
        Some((user.len(), pass.len()))
    })();
    raw.fill(0);
    res
}
