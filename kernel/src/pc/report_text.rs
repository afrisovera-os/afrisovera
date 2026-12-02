//! The field report's text rules, pure (no `crate::` paths, no `unsafe`): where the boot lines end, and what of the
//! Wi-Fi lines may leave this PC. report.rs uses it; fuzz-host compiles it unchanged by `#[path]` and tests it
//! (tests/report_text.rs), the banner split at every byte and the masking of every way a network name is printed.
#![forbid(unsafe_code)]
#![allow(dead_code)]

/// The shell's first line (shell.rs): the boot lines end with the line that holds it.
pub const BANNER: &[u8] = b"AfriSh ready.";

/// The boot lines are open.
pub const OPEN: u8 = 0;
/// The banner is in; the boot lines take the rest of its line, then close.
pub const BANNER_SEEN: u8 = 1;
/// Closed: everything goes to the latest ring.
pub const CLOSED: u8 = 2;

/// Put console bytes `b` into the boot lines `head[..*len]` while they are open; returns how many bytes of `b` were
/// taken (the rest belong to the latest ring). They close at the end of the banner's line, or when `head` is full.
/// The banner is looked for in `head` itself, from a banner's length before the new bytes, so it is found however a
/// print is cut into writes (the driver engineer's review, 21 Nov 2026); bytes after its line never enter `head`.
pub fn head_take(head: &mut [u8], len: &mut usize, state: &mut u8, b: &[u8]) -> usize {
    let mut used = 0;
    if *state == OPEN {
        let old = *len;
        let n = (head.len() - old).min(b.len());
        head[old..old + n].copy_from_slice(&b[..n]);
        let lo = old.saturating_sub(BANNER.len() - 1);
        match find(&head[lo..old + n], BANNER) {
            // a banner wholly before `old` would have been found by an earlier write, so it ends past `old`
            Some(p) => {
                let after = lo + p + BANNER.len();
                used = after - old;
                *len = after;
                *state = BANNER_SEEN;
            }
            None => {
                *len = old + n;
                if *len == head.len() {
                    *state = CLOSED;
                }
                return n;
            }
        }
    }
    if *state == BANNER_SEEN {
        let rest = &b[used..];
        let room = head.len() - *len;
        let (take, done) = match rest.iter().position(|&c| c == b'\n') {
            Some(k) if k < room => (k + 1, true),
            Some(_) => (0, true),
            None => (rest.len().min(room), rest.len() >= room),
        };
        head[*len..*len + take].copy_from_slice(&rest[..take]);
        *len += take;
        used += take;
        if done {
            *state = CLOSED;
        }
    }
    used
}

/// Every MAC address in `b` (six pairs of hex digits joined by ':' or '-') cut to its maker half,
/// `3c:52:82:--:--:--` (the hwscan rule, ARCHITECT_REVIEWS 13 Nov night: the device half adds nothing for
/// debugging, and reports sit where every session reads them).
pub fn mask_macs(b: &mut [u8]) {
    let hex = |c: u8| c.is_ascii_hexdigit();
    let mut i = 0;
    while i + 17 <= b.len() {
        let sep = b[i + 2];
        let is_mac = (sep == b':' || sep == b'-')
            && (0..6).all(|k| hex(b[i + 3 * k]) && hex(b[i + 3 * k + 1]))
            && (1..6).all(|k| b[i + 3 * k - 1] == sep)
            && (i == 0 || !(hex(b[i - 1]) || b[i - 1] == sep))
            && (i + 17 == b.len() || !(hex(b[i + 17]) || b[i + 17] == sep));
        if is_mac {
            for k in 3..6 {
                b[i + 3 * k] = b'-';
                b[i + 3 * k + 1] = b'-';
            }
            i += 17;
        } else {
            i += 1;
        }
    }
}

/// Star out key=value or token secrets for `AfriVPN` and `AfriFind` in field reports (same-length in-place redaction).
pub fn mask_vpn(b: &mut [u8]) {
    const KEYS: [&[u8]; 7] = [
        b"secret=",
        b"psk=",
        b"peer_pub=",
        b"vpn_secret=",
        b"AFRIFIND-UNLOCK:",
        b"AFRIFIND-WIPE:",
        b"sig=",
    ];
    let mut i = 0;
    while i < b.len() {
        let end = b[i..].iter().position(|&c| c == b'\n').map_or(b.len(), |k| i + k);
        let line = &mut b[i..end];
        for key in KEYS {
            let mut pos = 0usize;
            while pos + key.len() <= line.len() {
                if let Some(rel) = line[pos..].windows(key.len()).position(|w| w.eq_ignore_ascii_case(key)) {
                    let match_at = pos + rel;
                    let boundary = match_at == 0
                        || matches!(
                            line[match_at - 1],
                            b' ' | b'\t' | b'\r' | b',' | b';' | b':' | b'(' | b'[' | b'"' | b'\''
                        );
                    let val_start = match_at + key.len();
                    if !boundary {
                        pos = val_start;
                        continue;
                    }
                    let val_end = line[val_start..]
                        .iter()
                        .position(|&c| matches!(c, b' ' | b'\t' | b'\r' | b'\n' | b',' | b';' | b'"' | b'\''))
                        .map_or(line.len(), |k| val_start + k);
                    for c in &mut line[val_start..val_end] {
                        *c = b'*';
                    }
                    pos = val_end;
                } else {
                    break;
                }
            }
        }
        i = (end + 1).min(b.len());
    }
}

/// The report's whole masking, in report.rs's order: MACs to their maker half, then network names and passphrase
/// prompts, then mail credentials and DKIM seed lines, then AfriCloud pairing and cluster key material, then VPN/AfriFind secrets. The fuzz target report_mask runs this.
pub fn mask_all(b: &mut [u8]) {
    mask_macs(b);
    mask_wifi(b);
    mask_mail(b);
    mask_cloud(b);
    mask_vpn(b);
}

/// The refusal for any other address (the architect's words, 22 Nov 2026).
pub const LOCAL_ONLY: &str = "reports go only to a PC on this local network (10.x, 172.16 to 172.31.x, 192.168.x or 169.254.x)";

/// A report may go to this IPv4 address: a private or link-local one only (10/8, 172.16/12, 192.168/16, 169.254/16;
/// the architect's rule, 22 Nov 2026: diag on sends unattended for up to 30 minutes over plain TCP, so never off the
/// local network, until reports ride the mesh's Noise channel).
pub fn local_address(ip: [u8; 4]) -> bool {
    match ip {
        [10, ..] => true,
        [172, b, ..] => (16..=31).contains(&b),
        [192, 168, ..] => true,
        [169, 254, ..] => true,
        _ => false,
    }
}

/// The shell's prompt, as shell.rs prints it before echoing what is typed.
pub const PROMPT: &[u8] = b"afrisovera> ";

/// The verbs of a typed `wifi` command whose rest is never a network name (the architect's safe list, 22 Nov).
pub const WIFI_SAFE: [&[u8]; 5] = [b"scan", b"status", b"diag", b"up", b"down"];
/// The verbs of a typed `afrispot` command whose arguments carry no SSID or passphrase.
pub const AFRISPOT_SAFE: [&[u8]; 7] = [b"status", b"enable", b"disable", b"run", b"serve", b"iot-allow", b"selftest"];
/// The verbs of a typed `afrirelay` / `afriingress` command that never carry raw key material.
pub const AFRIRELAY_SAFE: [&[u8]; 4] = [b"edge", b"connector", b"seed", b"status"];
/// The verbs of a typed `afriadmin` command that never carry secret key material.
pub const AFRIADMIN_SAFE: [&[u8]; 6] = [b"status", b"preview", b"confirm", b"rollback", b"seedbase", b"selftest"];
/// The verbs of a typed `afrimail` command that never carry mailbox passwords or DKIM seeds.
pub const AFRIMAIL_SAFE: [&[u8]; 4] = [b"status", b"serve", b"zone", b"selftest"];
/// The verbs of a typed `africloud` command that never carry pairing codes or secret tokens.
pub const AFRICLOUD_SAFE: [&[u8]; 4] = [b"status", b"peers", b"seed", b"selftest"];

/// What separates the words of a typed line: spaces, tabs and the shell-like joiners.
fn sep(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b';' | b'|' | b'&')
}

/// An echoed command line (the prompt, then what was typed): from where it must be starred, if anywhere. The
/// architect's final rule (22 Nov): every whole word `wifi`, in any case, anywhere on the line (`more wifi connect X`,
/// `wifi scan; wifi connect X`, `WiFi Connect X`), whose next word is not on WIFI_SAFE (in any case) stars the line
/// from that next word to its end; the earliest such wins. A typed line holding edit or control bytes is starred whole
/// after the prompt, whatever it says, since an edit can hide a name or the word `wifi` itself in pieces (a tab or a
/// CR line end is not an edit). The kernel's own `wifi connect: ... '<name>'` lines do not start with the prompt; they keep
/// their quotes for the starring below.
fn typed_wifi(line: &[u8]) -> Option<usize> {
    let p = find(line, PROMPT)? + PROMPT.len();
    let rest = &line[p..];
    if rest.iter().any(|&c| (c < 0x20 && c != b'\r' && c != b'\t') || c == 0x7F) {
        return Some(p);
    }
    // the words, as (start, end) in `rest`
    let mut words = [(0usize, 0usize); 64];
    let mut n = 0;
    let mut k = 0;
    while k < rest.len() && n < words.len() {
        while k < rest.len() && sep(rest[k]) {
            k += 1;
        }
        let a = k;
        while k < rest.len() && !sep(rest[k]) && rest[k] != b'\r' {
            k += 1;
        }
        if k > a {
            words[n] = (a, k);
            n += 1;
        }
        if k < rest.len() && rest[k] == b'\r' {
            break;
        }
    }
    if n == words.len() {
        return Some(p); // a line of 64 words or more: too long to read word by word, so all of it
    }
    for w in 0..n {
        let (a, b) = words[w];
        if rest[a..b].eq_ignore_ascii_case(b"afrilink") && w + 2 < n {
            let sub = &rest[words[w + 1].0..words[w + 1].1];
            let arg = &rest[words[w + 2].0..words[w + 2].1];
            if sub.eq_ignore_ascii_case(b"mbim") {
                if !arg.eq_ignore_ascii_case(b"status") && !arg.eq_ignore_ascii_case(b"selftest") {
                    return Some(p + words[w + 2].0);
                }
            } else if sub.eq_ignore_ascii_case(b"pppoe") {
                let is_eth = arg.len() == 4
                    && arg[..3].eq_ignore_ascii_case(b"eth")
                    && (b'0'..=b'7').contains(&arg[3]);
                if is_eth {
                    if w + 3 < n {
                        return Some(p + words[w + 3].0);
                    }
                } else {
                    return Some(p + words[w + 2].0);
                }
            }
        }
        if rest[a..b].eq_ignore_ascii_case(b"afrispot") && w + 1 < n {
            let (va, vb) = words[w + 1];
            let verb = &rest[va..vb];
            if verb.eq_ignore_ascii_case(b"ap") {
                if w + 2 < n {
                    return Some(p + words[w + 2].0);
                }
            } else if !AFRISPOT_SAFE.iter().any(|s| verb.eq_ignore_ascii_case(s)) {
                return Some(p + va);
            }
        }
        if (rest[a..b].eq_ignore_ascii_case(b"afrirelay") || rest[a..b].eq_ignore_ascii_case(b"afriingress"))
            && w + 1 < n
        {
            let (va, vb) = words[w + 1];
            let verb = &rest[va..vb];
            if !AFRIRELAY_SAFE.iter().any(|s| verb.eq_ignore_ascii_case(s)) {
                return Some(p + va);
            }
        }
        if rest[a..b].eq_ignore_ascii_case(b"afriadmin") && w + 1 < n {
            let (va, vb) = words[w + 1];
            let verb = &rest[va..vb];
            if !AFRIADMIN_SAFE.iter().any(|s| verb.eq_ignore_ascii_case(s)) {
                return Some(p + va);
            }
        }
        if rest[a..b].eq_ignore_ascii_case(b"afrimail") && w + 1 < n {
            let (va, vb) = words[w + 1];
            let verb = &rest[va..vb];
            if !AFRIMAIL_SAFE.iter().any(|s| verb.eq_ignore_ascii_case(s)) {
                return Some(p + va);
            }
        }
        if rest[a..b].eq_ignore_ascii_case(b"africloud") && w + 1 < n {
            let (va, vb) = words[w + 1];
            let verb = &rest[va..vb];
            if !AFRICLOUD_SAFE.iter().any(|s| verb.eq_ignore_ascii_case(s)) {
                return Some(p + va);
            }
        }
        if rest[a..b].eq_ignore_ascii_case(b"vpn") && w + 1 < n {
            let (va, vb) = words[w + 1];
            let verb = &rest[va..vb];
            if verb.eq_ignore_ascii_case(b"set") && w + 2 < n {
                let (ka, kb) = words[w + 2];
                let fld = &rest[ka..kb];
                if (fld.eq_ignore_ascii_case(b"secret")
                    || fld.eq_ignore_ascii_case(b"psk")
                    || fld.eq_ignore_ascii_case(b"peer_pub")
                    || fld.eq_ignore_ascii_case(b"user"))
                    && w + 3 < n
                {
                    return Some(p + words[w + 3].0);
                }
            } else if !(verb.eq_ignore_ascii_case(b"status")
                || verb.eq_ignore_ascii_case(b"up")
                || verb.eq_ignore_ascii_case(b"down")
                || verb.eq_ignore_ascii_case(b"killswitch")
                || verb.eq_ignore_ascii_case(b"selftest")
                || verb.eq_ignore_ascii_case(b"load"))
            {
                return Some(p + va);
            }
        }
        if rest[a..b].eq_ignore_ascii_case(b"afrifind") && w + 1 < n {
            let (va, vb) = words[w + 1];
            let verb = &rest[va..vb];
            if (verb.eq_ignore_ascii_case(b"enroll")
                || verb.eq_ignore_ascii_case(b"unlock")
                || verb.eq_ignore_ascii_case(b"wipe")
                || verb.eq_ignore_ascii_case(b"lock"))
                && w + 2 < n
            {
                return Some(p + words[w + 2].0);
            }
        }
        if !rest[a..b].eq_ignore_ascii_case(b"wifi") {
            continue;
        }
        if w + 1 < n {
            let (va, vb) = words[w + 1];
            let verb = &rest[va..vb];
            if !WIFI_SAFE.iter().any(|s| verb.eq_ignore_ascii_case(s)) {
                return Some(p + va);
            }
        }
    }
    None
}

/// Where `needle` first starts in `hay`.
pub fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Where `needle` last starts in `hay`.
fn rfind(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).rposition(|w| w == needle)
}

pub fn contains(hay: &[u8], needle: &str) -> bool {
    find(hay, needle.as_bytes()).is_some()
}

/// No network names and no passphrase prompts leave this PC (the architect's verdict on diag, 21 Nov 2026). Every
/// way pc/wifinet.rs prints a name (the driver engineer's check, 21 Nov; MACs and BSSIDs are mask_macs's):
/// - `passphrase for '<name>' (...)`: the whole line becomes `[a passphrase prompt, left out]`;
/// - `wifi scan`'s rows after `wifi scan: N network(s) heard`, `  {name:<24} {bssid} ch ..`: everything before the
///   BSSID is starred, however long the name (a 32-letter name runs past the 24 columns); a row is tested first and
///   never ends the block, whatever its name holds;
/// - every other line holding "wifi" (`wifi connect: ...`, `wifi status: connected to ...`): from its first `'` to
///   its last is starred, so a name holding a `'` is starred whole; a line with one `'` alone is starred from it
///   to its end.
/// - a typed wifi command echoed after the prompt (any `wifi` word on the line, any case): from the word after
///   it to the line's end, unless that word is on WIFI_SAFE;
///   a typed line with edit bytes in it, everything after the prompt.
/// (`(hidden)` and `(a name that is not plain text)` are wifinet's own words, starred with the rest.)
pub fn mask_wifi(b: &mut [u8]) {
    let mut in_scan = false;
    let mut i = 0;
    while i < b.len() {
        let end = b[i..].iter().position(|&c| c == b'\n').map_or(b.len(), |k| i + k);
        let line = &b[i..end];
        // a scan row first, whatever its name says: names are chosen by whoever runs a network nearby, so nothing in a
        // row may end the scan block or be read as another kind of line (the architect, 21 Nov)
        if in_scan && line.starts_with(b"  ") {
            // the name, then one space, the 17-character BSSID and " ch " (the last one: the security word after it
            // is wifinet's own); the whole name region is starred, spaces too, so not even word lengths are left
            let stop = match rfind(line, b" ch ") {
                Some(p) if p >= 2 + 18 => p - 18,
                _ => line.len(),
            };
            for c in &mut b[i + 2..i + stop] {
                *c = b'*';
            }
        } else if let Some(at) = typed_wifi(line) {
            // a typed wifi command as the shell echoed it: a name there is not quoted (the Wi-Fi engineer and the
            // architect, 22 Nov)
            for c in &mut b[i + at..end] {
                *c = b'*';
            }
            in_scan = false;
        } else if contains(line, "passphrase for '") {
            for c in &mut b[i..end] {
                *c = b' ';
            }
            let tag = b"[a passphrase prompt, left out]";
            let n = tag.len().min(end - i);
            b[i..i + n].copy_from_slice(&tag[..n]);
            in_scan = false;
        } else {
            in_scan = contains(line, "network(s) heard");
            if contains(line, "wifi") || contains(line, "afrispot") {
                let first = line.iter().position(|&c| c == b'\'');
                let last = line.iter().rposition(|&c| c == b'\'');
                if let (Some(a), Some(z)) = (first, last) {
                    // two quotes or more: between the first and the last; one alone: from it to the line's end, since
                    // what it opens may be a name (a panic here once took every report down: the Wi-Fi engineer, 22 Nov)
                    let stop = if z > a { i + z } else { end };
                    for c in &mut b[i + a + 1..stop] {
                        *c = b'*';
                    }
                }
            }
        }
        i = end + 1;
    }
}

fn find_ascii_ci(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w.eq_ignore_ascii_case(needle))
}

/// Mask mail secrets in console/report lines: `afrimail` single-quoted arguments/secrets,
/// `AUTH PLAIN ...`, `LOGIN ...`, and `DKIM_SEED` / `dkim-seed` material.
pub fn mask_mail(b: &mut [u8]) {
    let mut i = 0;
    while i < b.len() {
        let end = b[i..].iter().position(|&c| c == b'\n').map_or(b.len(), |k| i + k);
        let line = &b[i..end];
        if let Some(p) = find_ascii_ci(line, b"AUTH PLAIN") {
            let after = i + p + b"AUTH PLAIN".len();
            if after < end && (b[after] == b' ' || b[after] == b'\t') {
                for c in &mut b[after + 1..end] {
                    *c = b'*';
                }
            }
        } else if let Some(p) = find_ascii_ci(line, b"DKIM_SEED")
            .or_else(|| find_ascii_ci(line, b"dkim-seed"))
        {
            let after = i + p + 9;
            if after < end {
                for c in &mut b[after..end] {
                    *c = b'*';
                }
            }
        } else if let Some(p) = find_ascii_ci(line, b"LOGIN ") {
            let after = i + p + b"LOGIN ".len();
            for c in &mut b[after..end] {
                *c = b'*';
            }
        } else if find_ascii_ci(line, b"afrimail").is_some()
            || find_ascii_ci(line, b"users.auth").is_some()
        {
            let first = line.iter().position(|&c| c == b'\'');
            let last = line.iter().rposition(|&c| c == b'\'');
            if let (Some(a), Some(z)) = (first, last) {
                let stop = if z > a { i + z } else { end };
                for c in &mut b[i + a + 1..stop] {
                    *c = b'*';
                }
            }
        }
        i = end + 1;
    }
}

/// Mask AfriCloud pairing codes and cluster secret tokens (`PAIR_CODE`, `CLUSTER_KEY`,
/// `BEACON_KEY`, `node.sk`, and single-quoted payloads on `africloud`/`afri-pair` lines).
pub fn mask_cloud(b: &mut [u8]) {
    let mut i = 0;
    while i < b.len() {
        let end = b[i..].iter().position(|&c| c == b'\n').map_or(b.len(), |k| i + k);
        let line = &b[i..end];
        let mut mask_from: Option<usize> = None;
        for tok in [
            b"PAIR_CODE".as_slice(),
            b"CLUSTER_KEY".as_slice(),
            b"BEACON_KEY".as_slice(),
            b"node.sk".as_slice(),
        ] {
            if let Some(p) = find_ascii_ci(line, tok) {
                let after = p + tok.len();
                mask_from = Some(mask_from.map_or(after, |cur| cur.min(after)));
            }
        }
        if let Some(at) = mask_from {
            for c in &mut b[i + at..end] {
                *c = b'*';
            }
        } else if find_ascii_ci(line, b"africloud").is_some()
            || find_ascii_ci(line, b"afri-pair").is_some()
        {
            let first = line.iter().position(|&c| c == b'\'');
            let last = line.iter().rposition(|&c| c == b'\'');
            if let (Some(a), Some(z)) = (first, last) {
                let stop = if z > a { i + z } else { end };
                for c in &mut b[i + a + 1..stop] {
                    *c = b'*';
                }
            }
        }
        i = end + 1;
    }
}
