//! Bounded SMTP server & client state machine (`#![no_std]`, `#![forbid(unsafe_code)]`).
//! Enforces CVE-2021-33515 (`STARTTLS` pipelining refusal & session state reset),
//! CVE-2023-51764-class bare-LF / bare-CR / NUL smuggling refusal, `AUTH PLAIN` TLS 1.3 gate,
//! `<= 16` recipients, and `<= 1 MiB` (`1,048,576` B) streaming dot-unstuffing.

use crate::util::{
    is_valid_hostname, next_crlf_line, push_bytes, push_u64_dec, starts_with_ignore_ascii_case,
    validate_email_addr, LineRead,
};

pub const SMTP_MAX_LINE: usize = 512;
pub const SMTP_MAX_RECIPIENTS: usize = 16;
pub const SMTP_MAX_ADDR_LEN: usize = 253;
pub const SMTP_MAX_MSG_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmtpCmd<'a> {
    Ehlo(&'a [u8]),
    Helo(&'a [u8]),
    Starttls,
    AuthPlain(Option<&'a [u8]>),
    MailFrom(&'a [u8]),
    RcptTo(&'a [u8]),
    Data,
    Rset,
    Noop,
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmtpCmdErr {
    Syntax,
    BadArg,
    UnsupportedAuth,
}

fn trim_ascii_sp(mut b: &[u8]) -> &[u8] {
    while let Some(&c) = b.first() {
        if c == b' ' {
            b = &b[1..];
        } else {
            break;
        }
    }
    while let Some(&c) = b.last() {
        if c == b' ' {
            b = &b[..b.len() - 1];
        } else {
            break;
        }
    }
    b
}

fn parse_angle_addr(arg: &[u8]) -> Option<&[u8]> {
    let arg = trim_ascii_sp(arg);
    if !arg.starts_with(b"<") {
        return None;
    }
    let close = arg.iter().position(|&b| b == b'>')?;
    let inner = &arg[1..close];
    if !validate_email_addr(inner) {
        return None;
    }
    let tail = trim_ascii_sp(&arg[close + 1..]);
    if tail.is_empty() {
        return Some(inner);
    }
    // Accept optional ESMTP `SIZE=<digits>` or `BODY=8BITMIME`/`BODY=7BIT` only.
    for param in tail.split(|&b| b == b' ') {
        if param.is_empty() {
            continue;
        }
        if starts_with_ignore_ascii_case(param, b"SIZE=") {
            let digits = &param[5..];
            if digits.is_empty() || digits.len() > 10 || !digits.iter().all(|b| b.is_ascii_digit()) {
                return None;
            }
        } else if !param.eq_ignore_ascii_case(b"BODY=8BITMIME")
            && !param.eq_ignore_ascii_case(b"BODY=7BIT")
            && !param.eq_ignore_ascii_case(b"SMTPUTF8")
        {
            return None;
        }
    }
    Some(inner)
}

/// Parse one SMTP command line (already stripped of `\r\n`, `<= 510` bytes).
pub fn parse_smtp_command(line: &[u8]) -> Result<SmtpCmd<'_>, SmtpCmdErr> {
    if line.is_empty() || line.len() > SMTP_MAX_LINE - 2 {
        return Err(SmtpCmdErr::Syntax);
    }
    if line.iter().any(|&b| b < 0x20 || b >= 0x7F) {
        return Err(SmtpCmdErr::Syntax);
    }
    if starts_with_ignore_ascii_case(line, b"EHLO ") {
        let dom = trim_ascii_sp(&line[5..]);
        if !is_valid_hostname(dom) {
            return Err(SmtpCmdErr::BadArg);
        }
        return Ok(SmtpCmd::Ehlo(dom));
    }
    if starts_with_ignore_ascii_case(line, b"HELO ") {
        let dom = trim_ascii_sp(&line[5..]);
        if !is_valid_hostname(dom) {
            return Err(SmtpCmdErr::BadArg);
        }
        return Ok(SmtpCmd::Helo(dom));
    }
    if line.eq_ignore_ascii_case(b"STARTTLS") {
        return Ok(SmtpCmd::Starttls);
    }
    if line.eq_ignore_ascii_case(b"AUTH PLAIN") {
        return Ok(SmtpCmd::AuthPlain(None));
    }
    if starts_with_ignore_ascii_case(line, b"AUTH PLAIN ") {
        let tok = trim_ascii_sp(&line[11..]);
        if tok.is_empty() || tok.contains(&b' ') {
            return Err(SmtpCmdErr::BadArg);
        }
        return Ok(SmtpCmd::AuthPlain(Some(tok)));
    }
    if starts_with_ignore_ascii_case(line, b"AUTH ") || line.eq_ignore_ascii_case(b"AUTH") {
        return Err(SmtpCmdErr::UnsupportedAuth);
    }
    if starts_with_ignore_ascii_case(line, b"MAIL FROM:") {
        let addr = parse_angle_addr(&line[10..]).ok_or(SmtpCmdErr::BadArg)?;
        return Ok(SmtpCmd::MailFrom(addr));
    }
    if starts_with_ignore_ascii_case(line, b"RCPT TO:") {
        let addr = parse_angle_addr(&line[8..]).ok_or(SmtpCmdErr::BadArg)?;
        return Ok(SmtpCmd::RcptTo(addr));
    }
    if line.eq_ignore_ascii_case(b"DATA") {
        return Ok(SmtpCmd::Data);
    }
    if line.eq_ignore_ascii_case(b"RSET") {
        return Ok(SmtpCmd::Rset);
    }
    if line.eq_ignore_ascii_case(b"NOOP") {
        return Ok(SmtpCmd::Noop);
    }
    if line.eq_ignore_ascii_case(b"QUIT") {
        return Ok(SmtpCmd::Quit);
    }
    Err(SmtpCmdErr::Syntax)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DataLinePhase {
    LineStart,
    Body,
    SawCr,
    LineDot,
    LineDotCr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataFeed {
    NeedMore,
    Done { consumed: usize },
    TooBig,
    BadLineEnding,
}

/// Streaming SMTP `DATA` dot-unstuffer enforcing canonical `\r\n`, rejecting bare `\n`/`\r`/NUL
/// and `\n.\r\n` smuggling, and capping decoded message bytes at `max_bytes` (`<= 1 MiB`).
#[derive(Clone, Copy, Debug)]
pub struct DataUnstuffer {
    phase: DataLinePhase,
    max_bytes: usize,
}

impl DataUnstuffer {
    pub const fn new(max_bytes: usize) -> Self {
        Self { phase: DataLinePhase::LineStart, max_bytes }
    }

    pub fn reset(&mut self) {
        self.phase = DataLinePhase::LineStart;
    }

    /// Feed `chunk` into `out[..*out_len]` (capacity >= `max_bytes`).
    pub fn feed(&mut self, chunk: &[u8], out: &mut [u8], out_len: &mut usize) -> DataFeed {
        let cap = self.max_bytes.min(out.len());
        for (idx, &b) in chunk.iter().enumerate() {
            if b == 0x00 {
                return DataFeed::BadLineEnding;
            }
            match self.phase {
                DataLinePhase::LineStart => match b {
                    b'\n' => return DataFeed::BadLineEnding,
                    b'\r' => self.phase = DataLinePhase::SawCr,
                    b'.' => self.phase = DataLinePhase::LineDot,
                    _ => {
                        if *out_len >= cap {
                            return DataFeed::TooBig;
                        }
                        out[*out_len] = b;
                        *out_len += 1;
                        self.phase = DataLinePhase::Body;
                    }
                },
                DataLinePhase::Body => match b {
                    b'\n' => return DataFeed::BadLineEnding,
                    b'\r' => self.phase = DataLinePhase::SawCr,
                    _ => {
                        if *out_len >= cap {
                            return DataFeed::TooBig;
                        }
                        out[*out_len] = b;
                        *out_len += 1;
                    }
                },
                DataLinePhase::SawCr => {
                    if b != b'\n' {
                        return DataFeed::BadLineEnding;
                    }
                    if *out_len + 2 > cap {
                        return DataFeed::TooBig;
                    }
                    out[*out_len] = b'\r';
                    out[*out_len + 1] = b'\n';
                    *out_len += 2;
                    self.phase = DataLinePhase::LineStart;
                }
                DataLinePhase::LineDot => match b {
                    b'\n' => return DataFeed::BadLineEnding,
                    b'\r' => self.phase = DataLinePhase::LineDotCr,
                    _ => {
                        if *out_len >= cap {
                            return DataFeed::TooBig;
                        }
                        out[*out_len] = b;
                        *out_len += 1;
                        self.phase = DataLinePhase::Body;
                    }
                },
                DataLinePhase::LineDotCr => {
                    if b != b'\n' {
                        return DataFeed::BadLineEnding;
                    }
                    return DataFeed::Done { consumed: idx + 1 };
                }
            }
        }
        DataFeed::NeedMore
    }
}

/// Bounded SMTP server session state machine.
pub struct SmtpSession {
    pub tls_active: bool,
    pub require_auth_for_relay: bool,
    pub ehlo_seen: bool,
    pub authenticated: bool,
    pub awaiting_auth_plain: bool,
    pub in_data: bool,
    pub mail_from: [u8; SMTP_MAX_ADDR_LEN],
    pub mail_from_len: usize,
    pub rcpt_to: [[u8; SMTP_MAX_ADDR_LEN]; SMTP_MAX_RECIPIENTS],
    pub rcpt_lens: [usize; SMTP_MAX_RECIPIENTS],
    pub rcpt_count: usize,
    pub data_unstuffer: DataUnstuffer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmtpStep {
    NeedMore,
    Reply { consumed: usize, reply: &'static [u8], close: bool },
    UpgradeStartTls { consumed: usize, reply: &'static [u8] },
    VerifyAuthPlain { consumed: usize, b64_start: usize, b64_end: usize },
    StartData { consumed: usize, reply: &'static [u8] },
}

impl SmtpSession {
    pub const fn new(tls_active: bool, require_auth_for_relay: bool) -> Self {
        Self {
            tls_active,
            require_auth_for_relay,
            ehlo_seen: false,
            authenticated: false,
            awaiting_auth_plain: false,
            in_data: false,
            mail_from: [0u8; SMTP_MAX_ADDR_LEN],
            mail_from_len: 0,
            rcpt_to: [[0u8; SMTP_MAX_ADDR_LEN]; SMTP_MAX_RECIPIENTS],
            rcpt_lens: [0usize; SMTP_MAX_RECIPIENTS],
            rcpt_count: 0,
            data_unstuffer: DataUnstuffer::new(SMTP_MAX_MSG_BYTES),
        }
    }

    pub fn clear_transaction(&mut self) {
        self.mail_from.fill(0);
        self.mail_from_len = 0;
        for slot in &mut self.rcpt_to {
            slot.fill(0);
        }
        self.rcpt_lens.fill(0);
        self.rcpt_count = 0;
        self.in_data = false;
        self.data_unstuffer.reset();
    }

    /// RFC 3207 §4.2 + CVE-2021-33515: reset all prior session/auth/transaction state on `STARTTLS`.
    pub fn on_starttls_upgraded(&mut self) {
        self.tls_active = true;
        self.ehlo_seen = false;
        self.authenticated = false;
        self.awaiting_auth_plain = false;
        self.clear_transaction();
    }

    pub fn mail_from_bytes(&self) -> &[u8] {
        &self.mail_from[..self.mail_from_len]
    }

    pub fn rcpt_bytes(&self, idx: usize) -> Option<&[u8]> {
        if idx < self.rcpt_count {
            Some(&self.rcpt_to[idx][..self.rcpt_lens[idx]])
        } else {
            None
        }
    }

    /// Process the next SMTP command line from `buf` (`plain_buf[..plain_len]`).
    pub fn step_command(&mut self, buf: &[u8]) -> SmtpStep {
        let (line, consumed) = match next_crlf_line(buf, SMTP_MAX_LINE) {
            LineRead::Incomplete => return SmtpStep::NeedMore,
            LineRead::TooLong => {
                return SmtpStep::Reply {
                    consumed: buf.len(),
                    reply: b"500 5.5.2 Line too long\r\n",
                    close: false,
                }
            }
            LineRead::BadLineEnding => {
                return SmtpStep::Reply {
                    consumed: buf.len(),
                    reply: b"500 5.5.2 Invalid line ending\r\n",
                    close: true,
                }
            }
            LineRead::Complete { line, next_off } => (line, next_off),
        };

        if self.awaiting_auth_plain {
            self.awaiting_auth_plain = false;
            if line == b"*" {
                return SmtpStep::Reply {
                    consumed,
                    reply: b"501 5.7.0 Authentication canceled\r\n",
                    close: false,
                };
            }
            if line.is_empty() || line.iter().any(|&b| b <= 0x20 || b >= 0x7F) {
                return SmtpStep::Reply {
                    consumed,
                    reply: b"535 5.7.8 Authentication credentials invalid\r\n",
                    close: false,
                };
            }
            return SmtpStep::VerifyAuthPlain { consumed, b64_start: 0, b64_end: line.len() };
        }

        let cmd = match parse_smtp_command(line) {
            Ok(c) => c,
            Err(SmtpCmdErr::UnsupportedAuth) => {
                if !self.tls_active {
                    return SmtpStep::Reply {
                        consumed,
                        reply: b"530 5.7.0 Must issue a STARTTLS command first\r\n",
                        close: false,
                    };
                }
                return SmtpStep::Reply {
                    consumed,
                    reply: b"504 5.5.4 Unrecognized authentication type\r\n",
                    close: false,
                };
            }
            Err(_) => {
                return SmtpStep::Reply {
                    consumed,
                    reply: b"501 5.5.4 Syntax or argument error\r\n",
                    close: false,
                }
            }
        };

        match cmd {
            SmtpCmd::Ehlo(_) => {
                self.ehlo_seen = true;
                self.clear_transaction();
                let reply: &'static [u8] = if self.tls_active {
                    b"250-mail\r\n250-SIZE 1048576\r\n250-8BITMIME\r\n250 AUTH PLAIN\r\n"
                } else {
                    b"250-mail\r\n250-SIZE 1048576\r\n250-8BITMIME\r\n250 STARTTLS\r\n"
                };
                SmtpStep::Reply { consumed, reply, close: false }
            }
            SmtpCmd::Helo(_) => {
                self.ehlo_seen = true;
                self.clear_transaction();
                SmtpStep::Reply { consumed, reply: b"250 mail\r\n", close: false }
            }
            SmtpCmd::Starttls => {
                if self.tls_active {
                    return SmtpStep::Reply {
                        consumed,
                        reply: b"503 5.5.1 TLS already active\r\n",
                        close: false,
                    };
                }
                // CVE-2021-33515: reject any pipelined cleartext bytes after STARTTLS\r\n and close.
                if buf.len() > consumed {
                    return SmtpStep::Reply {
                        consumed: buf.len(),
                        reply: b"501 5.5.4 Pipelining after STARTTLS forbidden\r\n",
                        close: true,
                    };
                }
                SmtpStep::UpgradeStartTls { consumed, reply: b"220 2.0.0 Ready to start TLS\r\n" }
            }
            SmtpCmd::AuthPlain(opt) => {
                if !self.tls_active {
                    return SmtpStep::Reply {
                        consumed,
                        reply: b"530 5.7.0 Must issue a STARTTLS command first\r\n",
                        close: false,
                    };
                }
                if !self.ehlo_seen {
                    return SmtpStep::Reply {
                        consumed,
                        reply: b"503 5.5.1 Send EHLO first\r\n",
                        close: false,
                    };
                }
                if self.authenticated {
                    return SmtpStep::Reply {
                        consumed,
                        reply: b"503 5.5.1 Already authenticated\r\n",
                        close: false,
                    };
                }
                match opt {
                    Some(tok) => {
                        let base = line.as_ptr() as usize;
                        let off = tok.as_ptr() as usize - base;
                        SmtpStep::VerifyAuthPlain {
                            consumed,
                            b64_start: off,
                            b64_end: off + tok.len(),
                        }
                    }
                    None => {
                        self.awaiting_auth_plain = true;
                        SmtpStep::Reply { consumed, reply: b"334 \r\n", close: false }
                    }
                }
            }
            SmtpCmd::MailFrom(addr) => {
                if !self.ehlo_seen {
                    return SmtpStep::Reply {
                        consumed,
                        reply: b"503 5.5.1 Send EHLO first\r\n",
                        close: false,
                    };
                }
                if self.require_auth_for_relay && !self.authenticated {
                    return SmtpStep::Reply {
                        consumed,
                        reply: if self.tls_active {
                            b"530 5.7.0 Authentication required\r\n"
                        } else {
                            b"530 5.7.0 Must issue a STARTTLS command first\r\n"
                        },
                        close: false,
                    };
                }
                self.clear_transaction();
                self.mail_from[..addr.len()].copy_from_slice(addr);
                self.mail_from_len = addr.len();
                SmtpStep::Reply { consumed, reply: b"250 2.1.0 Ok\r\n", close: false }
            }
            SmtpCmd::RcptTo(addr) => {
                if self.mail_from_len == 0 {
                    return SmtpStep::Reply {
                        consumed,
                        reply: b"503 5.5.1 Need MAIL FROM first\r\n",
                        close: false,
                    };
                }
                if self.rcpt_count >= SMTP_MAX_RECIPIENTS {
                    return SmtpStep::Reply {
                        consumed,
                        reply: b"452 4.5.3 Too many recipients\r\n",
                        close: false,
                    };
                }
                let idx = self.rcpt_count;
                self.rcpt_to[idx][..addr.len()].copy_from_slice(addr);
                self.rcpt_lens[idx] = addr.len();
                self.rcpt_count += 1;
                SmtpStep::Reply { consumed, reply: b"250 2.1.5 Ok\r\n", close: false }
            }
            SmtpCmd::Data => {
                if self.mail_from_len == 0 || self.rcpt_count == 0 {
                    return SmtpStep::Reply {
                        consumed,
                        reply: b"503 5.5.1 Need MAIL FROM and RCPT TO first\r\n",
                        close: false,
                    };
                }
                self.in_data = true;
                self.data_unstuffer.reset();
                SmtpStep::StartData {
                    consumed,
                    reply: b"354 End data with <CR><LF>.<CR><LF>\r\n",
                }
            }
            SmtpCmd::Rset => {
                self.clear_transaction();
                SmtpStep::Reply { consumed, reply: b"250 2.0.0 Ok\r\n", close: false }
            }
            SmtpCmd::Noop => SmtpStep::Reply { consumed, reply: b"250 2.0.0 Ok\r\n", close: false },
            SmtpCmd::Quit => SmtpStep::Reply {
                consumed,
                reply: b"221 2.0.0 Bye\r\n",
                close: true,
            },
        }
    }
}

/// Parse one SMTP server response line (`XYZ[ -]<text>` without trailing `\r\n`).
/// Returns `Ok((code, has_more_lines, text))`.
pub fn parse_smtp_reply_line(line: &[u8]) -> Result<(u16, bool, &[u8]), ()> {
    if line.len() < 3 || !line[..3].iter().all(|b| b.is_ascii_digit()) {
        return Err(());
    }
    let code = (line[0] - b'0') as u16 * 100 + (line[1] - b'0') as u16 * 10 + (line[2] - b'0') as u16;
    if line.len() == 3 {
        return Ok((code, false, b""));
    }
    let more = match line[3] {
        b'-' => true,
        b' ' => false,
        _ => return Err(()),
    };
    Ok((code, more, &line[4..]))
}

/// Format an SMTP client command line (`EHLO`, `MAIL FROM`, `RCPT TO`) safely into `out`.
pub fn format_smtp_client_cmd(verb: &[u8], arg: &[u8], angle: bool, out: &mut [u8]) -> Option<usize> {
    if arg.iter().any(|&b| b < 0x20 || b >= 0x7F || b == b'<' || b == b'>') {
        return None;
    }
    let mut pos = 0usize;
    push_bytes(out, &mut pos, verb)?;
    if angle {
        push_bytes(out, &mut pos, b"<")?;
        push_bytes(out, &mut pos, arg)?;
        push_bytes(out, &mut pos, b">")?;
    } else {
        push_bytes(out, &mut pos, arg)?;
    }
    push_bytes(out, &mut pos, b"\r\n")?;
    Some(pos)
}

/// Dot-stuff `msg` for outbound SMTP `DATA`, appending the terminating `\r\n.\r\n`.
pub fn dot_stuff_smtp_data(msg: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut pos = 0usize;
    let mut at_line_start = true;
    let mut i = 0usize;
    while i < msg.len() {
        let b = msg[i];
        if b == 0x00 {
            return None;
        }
        if at_line_start && b == b'.' {
            push_bytes(out, &mut pos, b"..")?;
            at_line_start = false;
        } else {
            push_bytes(out, &mut pos, &[b])?;
            at_line_start = i > 0 && msg[i - 1] == b'\r' && b == b'\n';
        }
        i += 1;
    }
    if msg.ends_with(b"\r\n") || msg.is_empty() {
        push_bytes(out, &mut pos, b".\r\n")?;
    } else {
        push_bytes(out, &mut pos, b"\r\n.\r\n")?;
    }
    Some(pos)
}

/// Format a `250` or `452` reply with count helper if needed.
pub fn format_smtp_status(code: u16, msg: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut pos = 0usize;
    push_u64_dec(out, &mut pos, code as u64)?;
    push_bytes(out, &mut pos, b" ")?;
    push_bytes(out, &mut pos, msg)?;
    push_bytes(out, &mut pos, b"\r\n")?;
    Some(pos)
}
