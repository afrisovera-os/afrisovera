//! Pure `#![no_std]` `#![forbid(unsafe_code)]` SC-9 deterministic server plan compiler
//! and fail-closed privilege validator. Zero external crates, zero heap, zero ambient authority.
#![no_std]
#![forbid(unsafe_code)]

pub const MAX_DOMAIN_LEN: usize = 253;
pub const MAX_VFS_PATH_LEN: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AppKind {
    StaticSite,
    CloudDrive,
    DarajaCell,
    RelayServer,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EgressKind {
    Offline,
    LanOnly,
    Allowlist,
    FullWan,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PlanErr {
    Malformed,
    BadDomain,
    OverPrivileged,
    QuotaExceeded,
    RamCapExceeded,
    BufferTooSmall,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct AdminIntent {
    pub domain: [u8; MAX_DOMAIN_LEN],
    pub domain_len: u8,
    pub app_kind: AppKind,
    pub storage_mib: u32,
    pub ram_cap_mib: u32,
    pub enable_cloud_drive: bool,
    pub enable_relay: bool,
    pub host_ram_mib: u32,
    pub host_free_blocks: u64,
    pub host_total_blocks: u64,
    pub host_block_bytes: u32,
    pub requested_vfs_path: [u8; MAX_VFS_PATH_LEN],
    pub requested_vfs_len: u8,
    pub requested_egress: EgressKind,
    pub requested_raw_sockets: bool,
    pub requested_wildcard_domain: bool,
}

impl AdminIntent {
    pub const fn new_empty(host_ram_mib: u32, host_free_blocks: u64, host_total_blocks: u64, host_block_bytes: u32) -> Self {
        Self {
            domain: [0; MAX_DOMAIN_LEN],
            domain_len: 0,
            app_kind: AppKind::StaticSite,
            storage_mib: 0,
            ram_cap_mib: 64,
            enable_cloud_drive: false,
            enable_relay: false,
            host_ram_mib,
            host_free_blocks,
            host_total_blocks,
            host_block_bytes,
            requested_vfs_path: [0; MAX_VFS_PATH_LEN],
            requested_vfs_len: 0,
            requested_egress: EgressKind::Offline,
            requested_raw_sockets: false,
            requested_wildcard_domain: false,
        }
    }

    pub fn domain_bytes(&self) -> &[u8] {
        &self.domain[..self.domain_len as usize]
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct AdminManifest {
    pub domain: [u8; MAX_DOMAIN_LEN],
    pub domain_len: u8,
    pub app_kind: AppKind,
    pub drive_enabled: bool,
    pub relay_enabled: bool,
    pub drive_quota_mib: u32,
    pub ram_cap_mib: u32,
    pub ports: [u16; 4],
    pub cell_egress: EgressKind,
    pub vfs_scope: &'static str,
}

impl AdminManifest {
    pub fn domain_bytes(&self) -> &[u8] {
        &self.domain[..self.domain_len as usize]
    }
}

fn normalize_domain(raw: &[u8], out: &mut [u8; MAX_DOMAIN_LEN]) -> Option<usize> {
    if raw.is_empty() || raw.len() > MAX_DOMAIN_LEN {
        return None;
    }
    let mut label_len = 0usize;
    let mut prev_dot = true;
    let mut last_byte = 0u8;
    for (i, &b) in raw.iter().enumerate() {
        if b == b'.' {
            if prev_dot || label_len == 0 || last_byte == b'-' {
                return None;
            }
            out[i] = b'.';
            label_len = 0;
            prev_dot = true;
            last_byte = b;
            continue;
        }
        let lower = if b.is_ascii_uppercase() { b + 32 } else { b };
        if !(lower.is_ascii_lowercase() || lower.is_ascii_digit() || lower == b'-') {
            return None;
        }
        if prev_dot && lower == b'-' {
            return None;
        }
        label_len += 1;
        if label_len > 63 {
            return None;
        }
        out[i] = lower;
        prev_dot = false;
        last_byte = lower;
    }
    if prev_dot || last_byte == b'-' {
        return None;
    }
    Some(raw.len())
}

fn is_allowed_vfs_scope(raw: &[u8]) -> Option<&'static str> {
    if raw.is_empty() {
        return Some("/srv/www");
    }
    if raw.len() > MAX_VFS_PATH_LEN {
        return None;
    }
    if raw.iter().any(|&b| b == 0 || b == b'\\' || b < 0x20 || b >= 0x7F) {
        return None;
    }
    let trimmed = raw.strip_prefix(b"/").unwrap_or(raw);
    let trimmed = trimmed.strip_suffix(b"/").unwrap_or(trimmed);
    if trimmed.is_empty() {
        return None;
    }
    for seg in trimmed.split(|&b| b == b'/') {
        if seg.is_empty() || seg == b"." || seg == b".." || seg.starts_with(b".") {
            return None;
        }
    }
    if trimmed == b"srv/www" || trimmed.starts_with(b"srv/www/") {
        Some("/srv/www")
    } else if trimmed == b"srv/drive" || trimmed.starts_with(b"srv/drive/") {
        Some("/srv/drive")
    } else if trimmed == b"etc/afrihost/zones" || trimmed.starts_with(b"etc/afrihost/zones/") {
        Some("/etc/afrihost/zones")
    } else if trimmed == b"srv/acme-challenge" || trimmed.starts_with(b"srv/acme-challenge/") {
        Some("/srv/acme-challenge")
    } else {
        None
    }
}

/// Build a safe plain-words preset (`0` = Private Web + Cloud Drive, `1` = Static Site Cell, `2` = Relay Node).
pub fn preset_intent(
    preset_id: u8,
    domain_raw: &[u8],
    host_ram_mib: u32,
    host_free_blocks: u64,
    host_total_blocks: u64,
    host_block_bytes: u32,
) -> Result<AdminIntent, PlanErr> {
    let mut intent = AdminIntent::new_empty(host_ram_mib, host_free_blocks, host_total_blocks, host_block_bytes);
    let dn = normalize_domain(domain_raw, &mut intent.domain).ok_or(PlanErr::BadDomain)?;
    intent.domain_len = dn as u8;
    let free_mib = ((host_free_blocks.saturating_mul(host_block_bytes as u64)) / (1024 * 1024)) as u32;
    let safe_drive_mib = ((free_mib as u64 * 50) / 100).max(1).min(4096) as u32;
    let safe_ram_mib = ((host_ram_mib as u64 * 25) / 100).clamp(32, 512) as u32;
    match preset_id {
        0 => {
            intent.app_kind = AppKind::CloudDrive;
            intent.enable_cloud_drive = true;
            intent.storage_mib = safe_drive_mib;
            intent.ram_cap_mib = safe_ram_mib;
            intent.requested_egress = EgressKind::Offline;
        }
        1 => {
            intent.app_kind = AppKind::StaticSite;
            intent.enable_cloud_drive = false;
            intent.storage_mib = 0;
            intent.ram_cap_mib = safe_ram_mib.min(256);
            intent.requested_egress = EgressKind::Offline;
        }
        2 => {
            intent.app_kind = AppKind::RelayServer;
            intent.enable_cloud_drive = false;
            intent.enable_relay = true;
            intent.storage_mib = 0;
            intent.ram_cap_mib = safe_ram_mib;
            intent.requested_egress = EgressKind::LanOnly;
        }
        _ => return Err(PlanErr::Malformed),
    }
    Ok(intent)
}

/// Fail-closed privilege validator and deterministic manifest compiler.
pub fn compile_plan(intent: &AdminIntent) -> Result<AdminManifest, PlanErr> {
    if intent.requested_raw_sockets || intent.requested_wildcard_domain {
        return Err(PlanErr::OverPrivileged);
    }
    let raw_dom = intent.domain_bytes();
    if raw_dom.contains(&b'*') {
        return Err(PlanErr::OverPrivileged);
    }
    let mut norm_dom = [0u8; MAX_DOMAIN_LEN];
    let dn = normalize_domain(raw_dom, &mut norm_dom).ok_or(PlanErr::BadDomain)?;

    let vfs_raw = &intent.requested_vfs_path[..intent.requested_vfs_len as usize];
    let vfs_scope = is_allowed_vfs_scope(vfs_raw).ok_or(PlanErr::OverPrivileged)?;

    if matches!(intent.app_kind, AppKind::StaticSite | AppKind::DarajaCell | AppKind::CloudDrive)
        && intent.requested_egress == EgressKind::FullWan
    {
        return Err(PlanErr::OverPrivileged);
    }
    if intent.app_kind == AppKind::StaticSite && vfs_scope == "/srv/drive" && !intent.enable_cloud_drive {
        return Err(PlanErr::OverPrivileged);
    }

    if intent.host_ram_mib == 0
        || intent.ram_cap_mib == 0
        || (intent.ram_cap_mib as u64).saturating_mul(100) > (intent.host_ram_mib as u64).saturating_mul(85)
    {
        return Err(PlanErr::RamCapExceeded);
    }

    let drive_enabled = intent.enable_cloud_drive || intent.app_kind == AppKind::CloudDrive;
    let quota_mib = if drive_enabled || intent.storage_mib > 0 {
        if intent.host_block_bytes == 0 || intent.host_total_blocks == 0 || intent.host_free_blocks == 0 {
            return Err(PlanErr::QuotaExceeded);
        }
        let req_bytes = (intent.storage_mib as u64).saturating_mul(1024 * 1024);
        let req_blocks = req_bytes.div_ceil(intent.host_block_bytes as u64);
        if req_blocks.saturating_mul(100) > intent.host_free_blocks.saturating_mul(80)
            || req_blocks >= intent.host_free_blocks
            || (intent.host_free_blocks - req_blocks).saturating_mul(4) <= intent.host_total_blocks
        {
            return Err(PlanErr::QuotaExceeded);
        }
        intent.storage_mib
    } else {
        0
    };

    let relay_enabled = intent.enable_relay || intent.app_kind == AppKind::RelayServer;
    let ports = if relay_enabled { [80, 443, 4401, 0] } else { [80, 443, 0, 0] };
    let final_scope = if drive_enabled { "/srv/drive" } else { vfs_scope };
    let cell_egress = match intent.requested_egress {
        EgressKind::LanOnly => EgressKind::LanOnly,
        EgressKind::Allowlist => EgressKind::Allowlist,
        _ => EgressKind::Offline,
    };

    Ok(AdminManifest {
        domain: norm_dom,
        domain_len: dn as u8,
        app_kind: intent.app_kind,
        drive_enabled,
        relay_enabled,
        drive_quota_mib: quota_mib,
        ram_cap_mib: intent.ram_cap_mib,
        ports,
        cell_egress,
        vfs_scope: final_scope,
    })
}

fn trim_ws(mut s: &[u8]) -> &[u8] {
    while let Some((&b, r)) = s.split_first() {
        if b == b' ' || b == b'\t' || b == b'\r' || b == b'\n' {
            s = r;
        } else {
            break;
        }
    }
    while let Some((&b, r)) = s.split_last() {
        if b == b' ' || b == b'\t' || b == b'\r' || b == b'\n' {
            s = r;
        } else {
            break;
        }
    }
    s
}

fn unquote(s: &[u8]) -> &[u8] {
    let s = trim_ws(s);
    if s.len() >= 2 && s[0] == b'"' && s[s.len() - 1] == b'"' {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn parse_u32_ascii(s: &[u8]) -> Option<u32> {
    let s = trim_ws(s);
    if s.is_empty() || s.len() > 10 {
        return None;
    }
    let mut v: u32 = 0;
    for &b in s {
        if !b.is_ascii_digit() {
            return None;
        }
        v = v.checked_mul(10)?.checked_add((b - b'0') as u32)?;
    }
    Some(v)
}

fn parse_bool_ascii(s: &[u8]) -> Option<bool> {
    let s = unquote(s);
    if s.eq_ignore_ascii_case(b"true") || s == b"1" || s.eq_ignore_ascii_case(b"yes") {
        Some(true)
    } else if s.eq_ignore_ascii_case(b"false") || s == b"0" || s.eq_ignore_ascii_case(b"no") {
        Some(false)
    } else {
        None
    }
}

/// Parse plain `key=value` lines or a flat JSON object into `AdminIntent`.
pub fn parse_intent_text(
    input: &[u8],
    host_ram_mib: u32,
    host_free_blocks: u64,
    host_total_blocks: u64,
    host_block_bytes: u32,
) -> Result<AdminIntent, PlanErr> {
    if input.is_empty() || input.len() > 2048 || input.contains(&0) {
        return Err(PlanErr::Malformed);
    }
    let mut intent = AdminIntent::new_empty(host_ram_mib, host_free_blocks, host_total_blocks, host_block_bytes);
    let trimmed = trim_ws(input);
    let body = if trimmed.starts_with(b"{") && trimmed.ends_with(b"}") {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    };
    let is_json = trimmed.starts_with(b"{");
    let mut saw_domain = false;
    let sep_fn = |&b: &u8| if is_json { b == b',' } else { b == b'\n' || b == b';' };
    for item in body.split(sep_fn) {
        let item = trim_ws(item);
        if item.is_empty() {
            continue;
        }
        let kv_sep = if is_json { b':' } else { b'=' };
        let Some(pos) = item.iter().position(|&b| b == kv_sep) else {
            return Err(PlanErr::Malformed);
        };
        let key = unquote(&item[..pos]);
        let val = unquote(&item[pos + 1..]);
        if key.eq_ignore_ascii_case(b"domain") {
            if val.contains(&b'*') {
                intent.requested_wildcard_domain = true;
            }
            if val.len() > MAX_DOMAIN_LEN {
                return Err(PlanErr::BadDomain);
            }
            intent.domain[..val.len()].copy_from_slice(val);
            intent.domain_len = val.len() as u8;
            saw_domain = true;
        } else if key.eq_ignore_ascii_case(b"app") || key.eq_ignore_ascii_case(b"app_kind") {
            intent.app_kind = if val.eq_ignore_ascii_case(b"static") {
                AppKind::StaticSite
            } else if val.eq_ignore_ascii_case(b"drive") {
                AppKind::CloudDrive
            } else if val.eq_ignore_ascii_case(b"cell") || val.eq_ignore_ascii_case(b"daraja") {
                AppKind::DarajaCell
            } else if val.eq_ignore_ascii_case(b"relay") {
                AppKind::RelayServer
            } else {
                return Err(PlanErr::Malformed);
            };
        } else if key.eq_ignore_ascii_case(b"storage_gb") {
            let gb = parse_u32_ascii(val).ok_or(PlanErr::Malformed)?;
            intent.storage_mib = gb.checked_mul(1024).ok_or(PlanErr::QuotaExceeded)?;
        } else if key.eq_ignore_ascii_case(b"storage_mib") {
            intent.storage_mib = parse_u32_ascii(val).ok_or(PlanErr::Malformed)?;
        } else if key.eq_ignore_ascii_case(b"ram_cap_mib") {
            intent.ram_cap_mib = parse_u32_ascii(val).ok_or(PlanErr::Malformed)?;
        } else if key.eq_ignore_ascii_case(b"enable_cloud_drive") || key.eq_ignore_ascii_case(b"cloud_drive") {
            intent.enable_cloud_drive = parse_bool_ascii(val).ok_or(PlanErr::Malformed)?;
        } else if key.eq_ignore_ascii_case(b"enable_relay") || key.eq_ignore_ascii_case(b"relay") {
            intent.enable_relay = parse_bool_ascii(val).ok_or(PlanErr::Malformed)?;
        } else if key.eq_ignore_ascii_case(b"vfs_scope") {
            if val.len() > MAX_VFS_PATH_LEN {
                return Err(PlanErr::OverPrivileged);
            }
            intent.requested_vfs_path[..val.len()].copy_from_slice(val);
            intent.requested_vfs_len = val.len() as u8;
        } else if key.eq_ignore_ascii_case(b"egress") {
            intent.requested_egress = if val.eq_ignore_ascii_case(b"offline") {
                EgressKind::Offline
            } else if val.eq_ignore_ascii_case(b"lan") || val.eq_ignore_ascii_case(b"lan_only") {
                EgressKind::LanOnly
            } else if val.eq_ignore_ascii_case(b"allowlist") {
                EgressKind::Allowlist
            } else if val.eq_ignore_ascii_case(b"full_wan") || val.eq_ignore_ascii_case(b"fullwan") {
                EgressKind::FullWan
            } else {
                return Err(PlanErr::Malformed);
            };
        } else if key.eq_ignore_ascii_case(b"raw_sockets") {
            intent.requested_raw_sockets = parse_bool_ascii(val).ok_or(PlanErr::Malformed)?;
        } else {
            return Err(PlanErr::Malformed);
        }
    }
    if !saw_domain {
        return Err(PlanErr::Malformed);
    }
    Ok(intent)
}

struct Writer<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> Writer<'a> {
    fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }
    fn push(&mut self, s: &[u8]) -> Option<()> {
        if self.pos + s.len() > self.buf.len() {
            return None;
        }
        self.buf[self.pos..self.pos + s.len()].copy_from_slice(s);
        self.pos += s.len();
        Some(())
    }
    fn push_u32(&mut self, mut v: u32) -> Option<()> {
        if v == 0 {
            return self.push(b"0");
        }
        let mut tmp = [0u8; 10];
        let mut n = 0usize;
        while v > 0 {
            tmp[n] = b'0' + (v % 10) as u8;
            v /= 10;
            n += 1;
        }
        while n > 0 {
            n -= 1;
            self.push(&[tmp[n]])?;
        }
        Some(())
    }
    fn push_ip(&mut self, ip: [u8; 4]) -> Option<()> {
        for (i, &b) in ip.iter().enumerate() {
            if i > 0 {
                self.push(b".")?;
            }
            self.push_u32(b as u32)?;
        }
        Some(())
    }
}

/// Emit deterministic `/etc/afrihost/site.conf` bytes.
pub fn format_site_conf(m: &AdminManifest, out: &mut [u8]) -> Option<usize> {
    let mut w = Writer::new(out);
    w.push(b"domain=")?;
    w.push(m.domain_bytes())?;
    w.push(b"\napp=")?;
    w.push(match m.app_kind {
        AppKind::StaticSite => b"static",
        AppKind::CloudDrive => b"drive",
        AppKind::DarajaCell => b"cell",
        AppKind::RelayServer => b"relay",
    })?;
    w.push(b"\ndrive=")?;
    w.push(if m.drive_enabled { b"1" } else { b"0" })?;
    w.push(b"\ndrive_quota_mib=")?;
    w.push_u32(m.drive_quota_mib)?;
    w.push(b"\nram_cap_mib=")?;
    w.push_u32(m.ram_cap_mib)?;
    w.push(b"\nrelay=")?;
    w.push(if m.relay_enabled { b"1" } else { b"0" })?;
    w.push(b"\negress=")?;
    w.push(match m.cell_egress {
        EgressKind::Offline => b"offline",
        EgressKind::LanOnly => b"lan_only",
        EgressKind::Allowlist => b"allowlist",
        EgressKind::FullWan => b"full_wan",
    })?;
    w.push(b"\nvfs_scope=")?;
    w.push(m.vfs_scope.as_bytes())?;
    w.push(b"\nports=")?;
    let mut first = true;
    for &p in &m.ports {
        if p == 0 {
            continue;
        }
        if !first {
            w.push(b",")?;
        }
        w.push_u32(p as u32)?;
        first = false;
    }
    w.push(b"\n")?;
    Some(w.pos)
}

/// Emit deterministic `/etc/afrihost/zones/<domain>` bytes.
pub fn format_zone_file(m: &AdminManifest, ip: [u8; 4], out: &mut [u8]) -> Option<usize> {
    let mut w = Writer::new(out);
    w.push(b"ORIGIN ")?;
    w.push(m.domain_bytes())?;
    w.push(b"\nTTL 300\n@ 300 IN A ")?;
    w.push_ip(ip)?;
    w.push(b"\nwww 300 IN A ")?;
    w.push_ip(ip)?;
    w.push(b"\n")?;
    Some(w.pos)
}

/// Emit plain-words preview summary (zero em dashes, zero ambient AI authority).
pub fn format_preview_summary(m: &AdminManifest, out: &mut [u8]) -> Option<usize> {
    let mut w = Writer::new(out);
    w.push(b"Domain: ")?;
    w.push(m.domain_bytes())?;
    w.push(b"\nStorage quota: ")?;
    w.push_u32(m.drive_quota_mib)?;
    w.push(b" MiB\nRAM limit: ")?;
    w.push_u32(m.ram_cap_mib)?;
    w.push(b" MiB\nPorts: ")?;
    let mut first = true;
    for &p in &m.ports {
        if p == 0 {
            continue;
        }
        if !first {
            w.push(b", ")?;
        }
        w.push_u32(p as u32)?;
        first = false;
    }
    w.push(b"\nCell egress: ")?;
    w.push(match m.cell_egress {
        EgressKind::Offline => b"Offline",
        EgressKind::LanOnly => b"LanOnly",
        EgressKind::Allowlist => b"Allowlist",
        EgressKind::FullWan => b"FullWan",
    })?;
    w.push(b"\nVFS scope: ")?;
    w.push(m.vfs_scope.as_bytes())?;
    w.push(b"\nAI write handles: 0\n")?;
    Some(w.pos)
}
