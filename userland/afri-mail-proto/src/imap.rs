//! Bounded IMAP4rev1 server parser & response formatter (`#![no_std]`, `#![forbid(unsafe_code)]`).
//! Refuses `LOGIN` on non-TLS connections, caps tag (`<= 32` B), line (`<= 1024` B), and sequence
//! ranges (`1..=4096`), and rejects `..`, `/`, `\`, or NUL in mailbox names.

use crate::util::{next_crlf_line, push_bytes, push_u64_dec, LineRead};

pub const IMAP_MAX_TAG: usize = 32;
pub const IMAP_MAX_LINE: usize = 1024;
pub const IMAP_MAX_SEQ: u32 = 4096;
pub const IMAP_MAX_CRED: usize = 128;

pub const FLAG_SEEN: u8 = 1 << 0;
pub const FLAG_DELETED: u8 = 1 << 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeqRange {
    pub start: u32,
    /// `u32::MAX` denotes `*` (highest message number).
    pub end: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FetchItems {
    pub flags: bool,
    pub rfc822_size: bool,
    pub body: bool,
    pub peek: bool,
    pub uid: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreOp {
    Add,
    Remove,
    Replace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImapCmd<'a> {
    Capability,
    Login { user: &'a [u8], pass: &'a [u8] },
    Select { mailbox: &'a [u8], examine: bool },
    List { reference: &'a [u8], pattern: &'a [u8] },
    Fetch { ranges: [SeqRange; 8], range_len: usize, items: FetchItems },
    Store { ranges: [SeqRange; 8], range_len: usize, op: StoreOp, silent: bool, flags: u8 },
    Expunge,
    Noop,
    Logout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImapParse<'a> {
    Incomplete,
    BadLineEnding,
    TooLong,
    Reject { consumed: usize, tag: &'a [u8], msg: &'static [u8] },
    Command { consumed: usize, tag: &'a [u8], cmd: ImapCmd<'a> },
}

fn is_valid_tag(tag: &[u8]) -> bool {
    if tag.is_empty() || tag.len() > IMAP_MAX_TAG {
        return false;
    }
    tag.iter().all(|&b| {
        (0x21..=0x7E).contains(&b)
            && !matches!(b, b'(' | b')' | b'{' | b'%' | b'*' | b'"' | b'\\' | b'+')
    })
}

/// Validate an IMAP mailbox name (rejects `..`, `/`, `\`, `*`, `%`, NUL, controls).
pub fn is_valid_mailbox_name(name: &[u8]) -> bool {
    if name.is_empty() || name.len() > 64 {
        return false;
    }
    if name.windows(2).any(|w| w == b"..") {
        return false;
    }
    name.iter().all(|&b| {
        (0x21..=0x7E).contains(&b) && !matches!(b, b'/' | b'\\' | b'*' | b'%' | b'"' | b'{' | b'}')
    })
}

fn parse_astring<'a>(mut s: &'a [u8]) -> Option<(&'a [u8], &'a [u8])> {
    while let Some(&b) = s.first() {
        if b == b' ' {
            s = &s[1..];
        } else {
            break;
        }
    }
    if s.is_empty() {
        return None;
    }
    if s[0] == b'"' {
        let rest = &s[1..];
        let close = rest.iter().position(|&b| b == b'"')?;
        let val = &rest[..close];
        if val.iter().any(|&b| b < 0x20 || b == 0x7F || b == b'\\') {
            return None;
        }
        Some((val, &rest[close + 1..]))
    } else {
        let end = s.iter().position(|&b| b == b' ').unwrap_or(s.len());
        let val = &s[..end];
        if val.iter().any(|&b| b < 0x21 || b >= 0x7F || matches!(b, b'"' | b'{' | b'(' | b')')) {
            return None;
        }
        Some((val, &s[end..]))
    }
}

fn trim_sp(mut s: &[u8]) -> &[u8] {
    while let Some(&b) = s.first() {
        if b == b' ' {
            s = &s[1..];
        } else {
            break;
        }
    }
    while let Some(&b) = s.last() {
        if b == b' ' {
            s = &s[..s.len() - 1];
        } else {
            break;
        }
    }
    s
}

fn parse_seq_num(s: &[u8]) -> Option<u32> {
    if s == b"*" {
        return Some(u32::MAX);
    }
    if s.is_empty() || s.len() > 5 || !s.iter().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut v = 0u32;
    for &b in s {
        v = v.checked_mul(10)?.checked_add((b - b'0') as u32)?;
    }
    if v == 0 || v > IMAP_MAX_SEQ {
        return None;
    }
    Some(v)
}

fn parse_seq_set(s: &[u8]) -> Option<([SeqRange; 8], usize)> {
    if s.is_empty() {
        return None;
    }
    let mut ranges = [SeqRange { start: 0, end: 0 }; 8];
    let mut n = 0usize;
    for part in s.split(|&b| b == b',') {
        if n >= ranges.len() || part.is_empty() {
            return None;
        }
        if let Some(colon) = part.iter().position(|&b| b == b':') {
            let a = parse_seq_num(&part[..colon])?;
            let b = parse_seq_num(&part[colon + 1..])?;
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            ranges[n] = SeqRange { start: lo, end: hi };
        } else {
            let a = parse_seq_num(part)?;
            ranges[n] = SeqRange { start: a, end: a };
        }
        n += 1;
    }
    Some((ranges, n))
}

fn parse_fetch_items(raw: &[u8]) -> Option<FetchItems> {
    let mut s = trim_sp(raw);
    if s.starts_with(b"(") && s.ends_with(b")") && s.len() >= 2 {
        s = trim_sp(&s[1..s.len() - 1]);
    }
    if s.is_empty() {
        return None;
    }
    let mut items = FetchItems { flags: false, rfc822_size: false, body: false, peek: false, uid: false };
    let mut any = false;
    for tok in s.split(|&b| b == b' ') {
        if tok.is_empty() {
            continue;
        }
        if tok.eq_ignore_ascii_case(b"FLAGS") {
            items.flags = true;
        } else if tok.eq_ignore_ascii_case(b"RFC822.SIZE") {
            items.rfc822_size = true;
        } else if tok.eq_ignore_ascii_case(b"BODY[]") || tok.eq_ignore_ascii_case(b"RFC822") {
            items.body = true;
        } else if tok.eq_ignore_ascii_case(b"BODY.PEEK[]") {
            items.body = true;
            items.peek = true;
        } else if tok.eq_ignore_ascii_case(b"UID") {
            items.uid = true;
        } else if tok.eq_ignore_ascii_case(b"FAST") {
            items.flags = true;
            items.rfc822_size = true;
        } else if tok.eq_ignore_ascii_case(b"ALL") || tok.eq_ignore_ascii_case(b"FULL") {
            items.flags = true;
            items.rfc822_size = true;
            items.body = true;
        } else {
            return None;
        }
        any = true;
    }
    if any { Some(items) } else { None }
}

fn parse_flag_list(raw: &[u8]) -> Option<u8> {
    let mut s = trim_sp(raw);
    if s.starts_with(b"(") && s.ends_with(b")") && s.len() >= 2 {
        s = trim_sp(&s[1..s.len() - 1]);
    }
    let mut mask = 0u8;
    for tok in s.split(|&b| b == b' ') {
        if tok.is_empty() {
            continue;
        }
        if tok.eq_ignore_ascii_case(b"\\Seen") {
            mask |= FLAG_SEEN;
        } else if tok.eq_ignore_ascii_case(b"\\Deleted") {
            mask |= FLAG_DELETED;
        } else {
            return None;
        }
    }
    Some(mask)
}

/// Parse one IMAP4rev1 command from `buf` (`\r\n`-terminated, strict line ending check).
pub fn parse_imap_command(buf: &[u8], tls_active: bool) -> ImapParse<'_> {
    let (line, consumed) = match next_crlf_line(buf, IMAP_MAX_LINE) {
        LineRead::Incomplete => return ImapParse::Incomplete,
        LineRead::TooLong => return ImapParse::TooLong,
        LineRead::BadLineEnding => return ImapParse::BadLineEnding,
        LineRead::Complete { line, next_off } => (line, next_off),
    };
    if line.iter().any(|&b| b < 0x20 || b >= 0x7F) {
        return ImapParse::BadLineEnding;
    }
    let Some(sp1) = line.iter().position(|&b| b == b' ') else {
        return ImapParse::Reject { consumed, tag: b"*", msg: b"BAD Missing tag or command" };
    };
    let tag = &line[..sp1];
    if !is_valid_tag(tag) {
        return ImapParse::Reject { consumed, tag: b"*", msg: b"BAD Invalid command tag" };
    }
    let rest = trim_sp(&line[sp1 + 1..]);
    let (verb, args) = match rest.iter().position(|&b| b == b' ') {
        Some(p) => (&rest[..p], trim_sp(&rest[p + 1..])),
        None => (rest, b"".as_slice()),
    };

    if verb.eq_ignore_ascii_case(b"CAPABILITY") && args.is_empty() {
        return ImapParse::Command { consumed, tag, cmd: ImapCmd::Capability };
    }
    if verb.eq_ignore_ascii_case(b"NOOP") && args.is_empty() {
        return ImapParse::Command { consumed, tag, cmd: ImapCmd::Noop };
    }
    if verb.eq_ignore_ascii_case(b"LOGOUT") && args.is_empty() {
        return ImapParse::Command { consumed, tag, cmd: ImapCmd::Logout };
    }
    if verb.eq_ignore_ascii_case(b"EXPUNGE") && args.is_empty() {
        return ImapParse::Command { consumed, tag, cmd: ImapCmd::Expunge };
    }
    if verb.eq_ignore_ascii_case(b"LOGIN") {
        if !tls_active {
            return ImapParse::Reject { consumed, tag, msg: b"NO [PRIVACYREQUIRED] TLS 1.3 required" };
        }
        let Some((user, rem)) = parse_astring(args) else {
            return ImapParse::Reject { consumed, tag, msg: b"BAD Invalid LOGIN arguments" };
        };
        let Some((pass, tail)) = parse_astring(rem) else {
            return ImapParse::Reject { consumed, tag, msg: b"BAD Invalid LOGIN password" };
        };
        if !trim_sp(tail).is_empty()
            || user.is_empty()
            || pass.is_empty()
            || user.len() > IMAP_MAX_CRED
            || pass.len() > IMAP_MAX_CRED
        {
            return ImapParse::Reject { consumed, tag, msg: b"BAD Invalid LOGIN length" };
        }
        return ImapParse::Command { consumed, tag, cmd: ImapCmd::Login { user, pass } };
    }
    if verb.eq_ignore_ascii_case(b"SELECT") || verb.eq_ignore_ascii_case(b"EXAMINE") {
        let examine = verb.eq_ignore_ascii_case(b"EXAMINE");
        let Some((mb, tail)) = parse_astring(args) else {
            return ImapParse::Reject { consumed, tag, msg: b"NO Invalid mailbox name" };
        };
        if !trim_sp(tail).is_empty() || !is_valid_mailbox_name(mb) {
            return ImapParse::Reject { consumed, tag, msg: b"NO Invalid mailbox name" };
        }
        return ImapParse::Command { consumed, tag, cmd: ImapCmd::Select { mailbox: mb, examine } };
    }
    if verb.eq_ignore_ascii_case(b"LIST") {
        let Some((r, rem)) = parse_astring(args) else {
            return ImapParse::Reject { consumed, tag, msg: b"BAD Invalid LIST arguments" };
        };
        let Some((p, tail)) = parse_astring(rem) else {
            return ImapParse::Reject { consumed, tag, msg: b"BAD Invalid LIST pattern" };
        };
        if !trim_sp(tail).is_empty()
            || r.windows(2).any(|w| w == b"..")
            || p.windows(2).any(|w| w == b"..")
            || r.contains(&b'\\')
            || p.contains(&b'\\')
        {
            return ImapParse::Reject { consumed, tag, msg: b"NO Invalid mailbox name" };
        }
        return ImapParse::Command { consumed, tag, cmd: ImapCmd::List { reference: r, pattern: p } };
    }
    if verb.eq_ignore_ascii_case(b"FETCH") {
        let Some(sp) = args.iter().position(|&b| b == b' ') else {
            return ImapParse::Reject { consumed, tag, msg: b"BAD Missing FETCH items" };
        };
        let Some((ranges, range_len)) = parse_seq_set(&args[..sp]) else {
            return ImapParse::Reject { consumed, tag, msg: b"BAD Invalid FETCH sequence set" };
        };
        let Some(items) = parse_fetch_items(&args[sp + 1..]) else {
            return ImapParse::Reject { consumed, tag, msg: b"BAD Unsupported FETCH items" };
        };
        return ImapParse::Command { consumed, tag, cmd: ImapCmd::Fetch { ranges, range_len, items } };
    }
    if verb.eq_ignore_ascii_case(b"STORE") {
        let Some(sp1) = args.iter().position(|&b| b == b' ') else {
            return ImapParse::Reject { consumed, tag, msg: b"BAD Missing STORE operation" };
        };
        let Some((ranges, range_len)) = parse_seq_set(&args[..sp1]) else {
            return ImapParse::Reject { consumed, tag, msg: b"BAD Invalid STORE sequence set" };
        };
        let rest_s = trim_sp(&args[sp1 + 1..]);
        let Some(sp2) = rest_s.iter().position(|&b| b == b' ') else {
            return ImapParse::Reject { consumed, tag, msg: b"BAD Missing STORE flags" };
        };
        let op_tok = &rest_s[..sp2];
        let (op, silent) = if op_tok.eq_ignore_ascii_case(b"+FLAGS") {
            (StoreOp::Add, false)
        } else if op_tok.eq_ignore_ascii_case(b"+FLAGS.SILENT") {
            (StoreOp::Add, true)
        } else if op_tok.eq_ignore_ascii_case(b"-FLAGS") {
            (StoreOp::Remove, false)
        } else if op_tok.eq_ignore_ascii_case(b"-FLAGS.SILENT") {
            (StoreOp::Remove, true)
        } else if op_tok.eq_ignore_ascii_case(b"FLAGS") {
            (StoreOp::Replace, false)
        } else if op_tok.eq_ignore_ascii_case(b"FLAGS.SILENT") {
            (StoreOp::Replace, true)
        } else {
            return ImapParse::Reject { consumed, tag, msg: b"BAD Invalid STORE operation" };
        };
        let Some(flags) = parse_flag_list(&rest_s[sp2 + 1..]) else {
            return ImapParse::Reject { consumed, tag, msg: b"BAD Unsupported STORE flags" };
        };
        return ImapParse::Command {
            consumed,
            tag,
            cmd: ImapCmd::Store { ranges, range_len, op, silent, flags },
        };
    }

    ImapParse::Reject { consumed, tag, msg: b"BAD Unknown or unsupported command" }
}

pub fn seq_matches(ranges: &[SeqRange], seq_1based: u32, max_seq: u32) -> bool {
    for r in ranges {
        let hi = if r.end == u32::MAX { max_seq } else { r.end };
        let lo = if r.start == u32::MAX { max_seq } else { r.start };
        let (a, b) = if lo <= hi { (lo, hi) } else { (hi, lo) };
        if seq_1based >= a && seq_1based <= b {
            return true;
        }
    }
    false
}

pub fn format_imap_tagged(tag: &[u8], status_and_msg: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut pos = 0usize;
    push_bytes(out, &mut pos, tag)?;
    push_bytes(out, &mut pos, b" ")?;
    push_bytes(out, &mut pos, status_and_msg)?;
    push_bytes(out, &mut pos, b"\r\n")?;
    Some(pos)
}

pub fn format_imap_flags(flags: u8, out: &mut [u8]) -> Option<usize> {
    let mut pos = 0usize;
    push_bytes(out, &mut pos, b"(")?;
    let mut first = true;
    if flags & FLAG_SEEN != 0 {
        push_bytes(out, &mut pos, b"\\Seen")?;
        first = false;
    }
    if flags & FLAG_DELETED != 0 {
        if !first {
            push_bytes(out, &mut pos, b" ")?;
        }
        push_bytes(out, &mut pos, b"\\Deleted")?;
    }
    push_bytes(out, &mut pos, b")")?;
    Some(pos)
}

/// Format the `* <seq> FETCH (...)` prefix (`out` gets header ending in `{len}\r\n` if `body_len` is `Some`).
pub fn format_imap_fetch_prefix(
    seq: u32,
    items: FetchItems,
    flags: u8,
    size: usize,
    out: &mut [u8],
) -> Option<usize> {
    let mut pos = 0usize;
    push_bytes(out, &mut pos, b"* ")?;
    push_u64_dec(out, &mut pos, seq as u64)?;
    push_bytes(out, &mut pos, b" FETCH (")?;
    let mut need_sp = false;
    if items.uid {
        push_bytes(out, &mut pos, b"UID ")?;
        push_u64_dec(out, &mut pos, seq as u64)?;
        need_sp = true;
    }
    if items.flags {
        if need_sp {
            push_bytes(out, &mut pos, b" ")?;
        }
        push_bytes(out, &mut pos, b"FLAGS ")?;
        let fl = format_imap_flags(flags, &mut out[pos..])?;
        pos += fl;
        need_sp = true;
    }
    if items.rfc822_size {
        if need_sp {
            push_bytes(out, &mut pos, b" ")?;
        }
        push_bytes(out, &mut pos, b"RFC822.SIZE ")?;
        push_u64_dec(out, &mut pos, size as u64)?;
        need_sp = true;
    }
    if items.body {
        if need_sp {
            push_bytes(out, &mut pos, b" ")?;
        }
        push_bytes(out, &mut pos, b"BODY[] {")?;
        push_u64_dec(out, &mut pos, size as u64)?;
        push_bytes(out, &mut pos, b"}\r\n")?;
    } else {
        push_bytes(out, &mut pos, b")\r\n")?;
    }
    Some(pos)
}
