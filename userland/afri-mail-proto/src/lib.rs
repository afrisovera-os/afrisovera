//! Allocation-free, `#![no_std]`, `#![forbid(unsafe_code)]` wire codecs and state machines for
//! AfriHost `SC-8c` Sovereign Mail (`userland/afri-mail`), zero external crates.

#![no_std]
#![forbid(unsafe_code)]

pub mod dkim;
pub mod imap;
pub mod smtp;
pub mod util;
pub mod zone;

pub use dkim::{
    build_dkim_signing_input, canonicalize_header_relaxed, decode_auth_plain, dkim_simple_body_hash,
    format_dkim_header_line, parse_rfc5322_headers, prepare_dkim_verify, DkimErr, DkimVerifyInput,
    HeaderErr, ParsedEmail, RawHeader, MAX_DKIM_INPUT_BYTES, MAX_RFC5322_HEADERS,
    MAX_RFC5322_HEADER_BYTES,
};
pub use imap::{
    format_imap_fetch_prefix, format_imap_flags, format_imap_tagged, is_valid_mailbox_name,
    parse_imap_command, seq_matches, FetchItems, ImapCmd, ImapParse, SeqRange, StoreOp,
    FLAG_DELETED, FLAG_SEEN, IMAP_MAX_CRED, IMAP_MAX_LINE, IMAP_MAX_SEQ, IMAP_MAX_TAG,
};
pub use smtp::{
    dot_stuff_smtp_data, format_smtp_client_cmd, format_smtp_status, parse_smtp_command,
    parse_smtp_reply_line, DataFeed, DataUnstuffer, SmtpCmd, SmtpCmdErr, SmtpSession, SmtpStep,
    SMTP_MAX_ADDR_LEN, SMTP_MAX_LINE, SMTP_MAX_MSG_BYTES, SMTP_MAX_RECIPIENTS,
};
pub use util::{
    b64_decode, b64_encode, is_valid_hostname, next_crlf_line, sha256, validate_email_addr,
    LineRead, Sha256,
};
pub use zone::format_mail_dns_zone;
