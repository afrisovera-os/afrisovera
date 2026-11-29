//! Strict, allocation-free, `#![forbid(unsafe_code)]` RFC 2131/2132 DHCPv4 and
//! RFC 4861 ICMPv6 Router Advertisement parser, lease table, and frame builder
//! for ring-3 `userland/afri-dhcpd` (`AfriSpot SC-11b`, `AFR-0001` 7.9).

#![no_std]
#![forbid(unsafe_code)]

pub const DHCP_MAGIC_COOKIE: [u8; 4] = [0x63, 0x82, 0x53, 0x63];
pub const BOOTREQUEST: u8 = 1;
pub const BOOTREPLY: u8 = 2;
pub const HTYPE_ETHERNET: u8 = 1;
pub const HLEN_ETHERNET: u8 = 6;
pub const MIN_DHCP_LEN: usize = 240;
pub const MAX_DHCP_INPUT: usize = 1500;
pub const MAX_DHCP_REPLY: usize = 512;
pub const MIN_BOOTP_REPLY_LEN: usize = 300;

pub const DHCPDISCOVER: u8 = 1;
pub const DHCPOFFER: u8 = 2;
pub const DHCPREQUEST: u8 = 3;
pub const DHCPDECLINE: u8 = 4;
pub const DHCPACK: u8 = 5;
pub const DHCPNAK: u8 = 6;
pub const DHCPRELEASE: u8 = 7;
pub const DHCPINFORM: u8 = 8;

pub const OPT_PAD: u8 = 0;
pub const OPT_SUBNET_MASK: u8 = 1;
pub const OPT_ROUTER: u8 = 3;
pub const OPT_DNS: u8 = 6;
pub const OPT_HOSTNAME: u8 = 12;
pub const OPT_DOMAIN_NAME: u8 = 15;
pub const OPT_REQUESTED_IP: u8 = 50;
pub const OPT_LEASE_TIME: u8 = 51;
pub const OPT_OVERLOAD: u8 = 52;
pub const OPT_MSG_TYPE: u8 = 53;
pub const OPT_SERVER_ID: u8 = 54;
pub const OPT_PARAM_REQ_LIST: u8 = 55;
pub const OPT_RENEWAL_T1: u8 = 58;
pub const OPT_REBIND_T2: u8 = 59;
pub const OPT_CLIENT_ID: u8 = 61;
pub const OPT_END: u8 = 255;

pub const VLAN_LAN: u16 = 1;
pub const VLAN_TRUSTED_ALT: u16 = 10;
pub const VLAN_GUEST: u16 = 20;
pub const VLAN_IOT: u16 = 30;

pub const MAX_LEASES: usize = 64;
pub const DEFAULT_LEASE_SECS: u32 = 3600;
pub const OFFER_HOLD_SECS: u32 = 60;
pub const DECLINE_HOLD_SECS: u32 = 600;
pub const POOL_START: u8 = 100;
pub const POOL_END: u8 = 199;

pub const ICMPV6_RA_TYPE: u8 = 134;
pub const ICMPV6_OPT_SLLA: u8 = 1;
pub const ICMPV6_OPT_PREFIX_INFO: u8 = 3;
pub const ICMPV6_OPT_RDNSS: u8 = 25;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DhcpError {
    BadSize,
    NotBootRequest,
    BadHardware,
    BadMagicCookie,
    BadMac,
    TruncatedOption,
    BadOptionLen,
    DuplicateOption,
    MissingMsgType,
    UnsupportedMsgType,
    TooManyOptions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubnetPool {
    pub vlan_id: u16,
    pub net_prefix: [u8; 3],
    pub gw_ip: [u8; 4],
    pub mask: [u8; 4],
    pub dns_ip: [u8; 4],
    pub pool_start: u8,
    pub pool_end: u8,
}

impl SubnetPool {
    /// Normalize `vlan_id` (`0` -> `1`) and return the configured subnet pool, or `None` if unassigned.
    pub const fn for_vlan(vlan_id: u16) -> Option<Self> {
        let vid = if vlan_id == 0 { VLAN_LAN } else { vlan_id };
        match vid {
            VLAN_LAN | VLAN_TRUSTED_ALT => Some(Self {
                vlan_id: vid,
                net_prefix: [192, 168, 50],
                gw_ip: [192, 168, 50, 1],
                mask: [255, 255, 255, 0],
                dns_ip: [192, 168, 50, 1],
                pool_start: POOL_START,
                pool_end: POOL_END,
            }),
            VLAN_GUEST => Some(Self {
                vlan_id: VLAN_GUEST,
                net_prefix: [192, 168, 60],
                gw_ip: [192, 168, 60, 1],
                mask: [255, 255, 255, 0],
                dns_ip: [192, 168, 60, 1],
                pool_start: POOL_START,
                pool_end: POOL_END,
            }),
            VLAN_IOT => Some(Self {
                vlan_id: VLAN_IOT,
                net_prefix: [192, 168, 70],
                gw_ip: [192, 168, 70, 1],
                mask: [255, 255, 255, 0],
                dns_ip: [192, 168, 70, 1],
                pool_start: POOL_START,
                pool_end: POOL_END,
            }),
            _ => None,
        }
    }

    pub const fn ip_for_host(&self, host: u8) -> [u8; 4] {
        [self.net_prefix[0], self.net_prefix[1], self.net_prefix[2], host]
    }

    pub const fn in_pool(&self, ip: [u8; 4]) -> bool {
        ip[0] == self.net_prefix[0]
            && ip[1] == self.net_prefix[1]
            && ip[2] == self.net_prefix[2]
            && ip[3] >= self.pool_start
            && ip[3] <= self.pool_end
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DhcpRequest {
    pub xid: u32,
    pub secs: u16,
    pub flags: u16,
    pub ciaddr: [u8; 4],
    pub giaddr: [u8; 4],
    pub chaddr: [u8; 6],
    pub msg_type: u8,
    pub requested_ip: Option<[u8; 4]>,
    pub server_id: Option<[u8; 4]>,
    pub hostname: [u8; 64],
    pub hostname_len: u8,
    pub param_list: [u8; 16],
    pub param_len: u8,
}

#[inline]
fn four(b: &[u8]) -> Option<[u8; 4]> {
    if b.len() < 4 {
        return None;
    }
    Some([b[0], b[1], b[2], b[3]])
}

/// Strictly parse an incoming RFC 2131/2132 DHCPv4 client packet with bounded option walking.
pub fn parse_dhcpv4(pkt: &[u8]) -> Result<DhcpRequest, DhcpError> {
    if pkt.len() < MIN_DHCP_LEN || pkt.len() > MAX_DHCP_INPUT {
        return Err(DhcpError::BadSize);
    }
    if pkt[0] != BOOTREQUEST {
        return Err(DhcpError::NotBootRequest);
    }
    if pkt[1] != HTYPE_ETHERNET || pkt[2] != HLEN_ETHERNET || pkt[3] > 16 {
        return Err(DhcpError::BadHardware);
    }
    if pkt[236..240] != DHCP_MAGIC_COOKIE {
        return Err(DhcpError::BadMagicCookie);
    }
    let chaddr = [pkt[28], pkt[29], pkt[30], pkt[31], pkt[32], pkt[33]];
    if chaddr == [0; 6] || (chaddr[0] & 1) != 0 {
        return Err(DhcpError::BadMac);
    }

    let xid = u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]);
    let secs = u16::from_be_bytes([pkt[8], pkt[9]]);
    let flags = u16::from_be_bytes([pkt[10], pkt[11]]);
    let ciaddr = [pkt[12], pkt[13], pkt[14], pkt[15]];
    let giaddr = [pkt[24], pkt[25], pkt[26], pkt[27]];

    let mut msg_type: Option<u8> = None;
    let mut requested_ip: Option<[u8; 4]> = None;
    let mut server_id: Option<[u8; 4]> = None;
    let mut hostname = [0u8; 64];
    let mut hostname_len = 0u8;
    let mut param_list = [0u8; 16];
    let mut param_len = 0u8;

    let mut o = 240usize;
    let mut steps = 0usize;
    let mut saw_overload = false;
    while o < pkt.len() {
        steps += 1;
        if steps > 128 {
            return Err(DhcpError::TooManyOptions);
        }
        let opt = pkt[o];
        if opt == OPT_END {
            break;
        }
        if opt == OPT_PAD {
            o += 1;
            continue;
        }
        if o + 1 >= pkt.len() {
            return Err(DhcpError::TruncatedOption);
        }
        let len = pkt[o + 1] as usize;
        let end = match o.checked_add(2).and_then(|v| v.checked_add(len)) {
            Some(v) if v <= pkt.len() => v,
            _ => return Err(DhcpError::TruncatedOption),
        };
        let val = &pkt[o + 2..end];
        match opt {
            OPT_MSG_TYPE => {
                if len != 1 {
                    return Err(DhcpError::BadOptionLen);
                }
                if msg_type.is_some() {
                    return Err(DhcpError::DuplicateOption);
                }
                let mt = val[0];
                if !(DHCPDISCOVER..=DHCPINFORM).contains(&mt) {
                    return Err(DhcpError::UnsupportedMsgType);
                }
                msg_type = Some(mt);
            }
            OPT_REQUESTED_IP => {
                if len != 4 {
                    return Err(DhcpError::BadOptionLen);
                }
                if requested_ip.is_some() {
                    return Err(DhcpError::DuplicateOption);
                }
                requested_ip = four(val);
            }
            OPT_SERVER_ID => {
                if len != 4 {
                    return Err(DhcpError::BadOptionLen);
                }
                if server_id.is_some() {
                    return Err(DhcpError::DuplicateOption);
                }
                server_id = four(val);
            }
            OPT_OVERLOAD => {
                if len != 1 || val[0] > 3 {
                    return Err(DhcpError::BadOptionLen);
                }
                if saw_overload {
                    return Err(DhcpError::DuplicateOption);
                }
                saw_overload = true;
            }
            OPT_LEASE_TIME => {
                if len != 4 {
                    return Err(DhcpError::BadOptionLen);
                }
            }
            OPT_CLIENT_ID => {
                if len < 2 {
                    return Err(DhcpError::BadOptionLen);
                }
            }
            OPT_HOSTNAME => {
                let cp = len.min(hostname.len());
                hostname[..cp].copy_from_slice(&val[..cp]);
                hostname_len = cp as u8;
            }
            OPT_PARAM_REQ_LIST => {
                if len == 0 {
                    return Err(DhcpError::BadOptionLen);
                }
                let cp = len.min(param_list.len());
                param_list[..cp].copy_from_slice(&val[..cp]);
                param_len = cp as u8;
            }
            _ => {}
        }
        o = end;
    }

    let mt = msg_type.ok_or(DhcpError::MissingMsgType)?;
    Ok(DhcpRequest {
        xid,
        secs,
        flags,
        ciaddr,
        giaddr,
        chaddr,
        msg_type: mt,
        requested_ip,
        server_id,
        hostname,
        hostname_len,
        param_list,
        param_len,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeaseEntry {
    pub used: bool,
    pub offered: bool,
    pub declined: bool,
    pub vlan_id: u16,
    pub mac: [u8; 6],
    pub ip: [u8; 4],
    pub xid: u32,
    pub expires_s: u32,
}

impl LeaseEntry {
    pub const fn empty() -> Self {
        Self {
            used: false,
            offered: false,
            declined: false,
            vlan_id: 0,
            mac: [0; 6],
            ip: [0; 4],
            xid: 0,
            expires_s: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DhcpReplyMeta {
    pub len: usize,
    pub dst_ip: [u8; 4],
    pub yiaddr: [u8; 4],
    pub msg_type: u8,
    pub vlan_id: u16,
}

pub struct LeaseTable {
    pub entries: [LeaseEntry; MAX_LEASES],
    pub offers_sent: u32,
    pub acks_sent: u32,
    pub naks_sent: u32,
    pub releases: u32,
    pub declines: u32,
}

impl LeaseTable {
    pub const fn new() -> Self {
        Self {
            entries: [LeaseEntry::empty(); MAX_LEASES],
            offers_sent: 0,
            acks_sent: 0,
            naks_sent: 0,
            releases: 0,
            declines: 0,
        }
    }

    pub fn expire(&mut self, now_s: u32) {
        for e in &mut self.entries {
            if e.used && e.expires_s <= now_s {
                *e = LeaseEntry::empty();
            }
        }
    }

    pub fn active_count(&self) -> usize {
        self.entries.iter().filter(|e| e.used && !e.offered && !e.declined).count()
    }

    pub fn find_by_mac(&self, vlan_id: u16, mac: [u8; 6]) -> Option<[u8; 4]> {
        let vid = if vlan_id == 0 { VLAN_LAN } else { vlan_id };
        self.entries
            .iter()
            .find(|e| e.used && !e.declined && e.vlan_id == vid && e.mac == mac)
            .map(|e| e.ip)
    }

    fn ip_in_use_by_other(&self, vlan_id: u16, ip: [u8; 4], mac: [u8; 6]) -> bool {
        self.entries.iter().any(|e| {
            e.used
                && e.vlan_id == vlan_id
                && e.ip == ip
                && (e.declined || e.mac != mac)
        })
    }

    fn alloc_slot_for(&mut self, vlan_id: u16, mac: [u8; 6]) -> Option<usize> {
        if let Some(i) = self
            .entries
            .iter()
            .position(|e| e.used && !e.declined && e.vlan_id == vlan_id && e.mac == mac)
        {
            return Some(i);
        }
        if let Some(i) = self.entries.iter().position(|e| !e.used) {
            return Some(i);
        }
        // Evict oldest offered slot first, then oldest active slot if table is full.
        if let Some((i, _)) = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.used && e.offered)
            .min_by_key(|(_, e)| e.expires_s)
        {
            return Some(i);
        }
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.used && !e.declined)
            .min_by_key(|(_, e)| e.expires_s)
            .map(|(i, _)| i)
    }

    fn pick_ip(&self, pool: &SubnetPool, mac: [u8; 6], preferred: Option<[u8; 4]>) -> Option<[u8; 4]> {
        if let Some(e) = self
            .entries
            .iter()
            .find(|e| e.used && !e.declined && e.vlan_id == pool.vlan_id && e.mac == mac)
        {
            return Some(e.ip);
        }
        if let Some(req_ip) = preferred {
            if pool.in_pool(req_ip) && !self.ip_in_use_by_other(pool.vlan_id, req_ip, mac) {
                return Some(req_ip);
            }
        }
        let span = (pool.pool_end - pool.pool_start) as usize + 1;
        // Deterministic start offset from client MAC, starting at .100 when unused or probing cleanly.
        let seed = ((mac[4] as usize) ^ (mac[5] as usize)) % span;
        for step in 0..span {
            let host = pool.pool_start + (((seed + step) % span) as u8);
            let cand = pool.ip_for_host(host);
            if !self.ip_in_use_by_other(pool.vlan_id, cand, mac) {
                return Some(cand);
            }
        }
        None
    }

    /// Process a raw DHCPv4 client payload arriving on `vlan_id`, updating lease state and
    /// formatting a reply (`OFFER`, `ACK`, or `NAK`) into `out` (`<= 512` B).
    pub fn process_packet(
        &mut self,
        vlan_id: u16,
        pkt: &[u8],
        now_s: u32,
        out: &mut [u8],
    ) -> Option<DhcpReplyMeta> {
        let pool = SubnetPool::for_vlan(vlan_id)?;
        let req = parse_dhcpv4(pkt).ok()?;
        self.expire(now_s);

        match req.msg_type {
            DHCPDISCOVER => {
                let ip = self.pick_ip(&pool, req.chaddr, req.requested_ip)?;
                let idx = self.alloc_slot_for(pool.vlan_id, req.chaddr)?;
                self.entries[idx] = LeaseEntry {
                    used: true,
                    offered: true,
                    declined: false,
                    vlan_id: pool.vlan_id,
                    mac: req.chaddr,
                    ip,
                    xid: req.xid,
                    expires_s: now_s.saturating_add(OFFER_HOLD_SECS),
                };
                let len = build_dhcpv4_reply(DHCPOFFER, &req, &pool, ip, DEFAULT_LEASE_SECS, out)?;
                self.offers_sent = self.offers_sent.saturating_add(1);
                let dst_ip = reply_dst_ip(&req, ip, DHCPOFFER);
                Some(DhcpReplyMeta {
                    len,
                    dst_ip,
                    yiaddr: ip,
                    msg_type: DHCPOFFER,
                    vlan_id: pool.vlan_id,
                })
            }
            DHCPREQUEST => {
                if let Some(sid) = req.server_id {
                    if sid != pool.gw_ip {
                        return None;
                    }
                }
                let target_ip = match req.requested_ip {
                    Some(ip) => ip,
                    None if req.ciaddr != [0; 4] => req.ciaddr,
                    None => match self.find_by_mac(pool.vlan_id, req.chaddr) {
                        Some(ip) => ip,
                        None => {
                            let len = build_dhcpv4_reply(DHCPNAK, &req, &pool, [0; 4], 0, out)?;
                            self.naks_sent = self.naks_sent.saturating_add(1);
                            return Some(DhcpReplyMeta {
                                len,
                                dst_ip: [255, 255, 255, 255],
                                yiaddr: [0; 4],
                                msg_type: DHCPNAK,
                                vlan_id: pool.vlan_id,
                            });
                        }
                    },
                };
                if !pool.in_pool(target_ip) || self.ip_in_use_by_other(pool.vlan_id, target_ip, req.chaddr) {
                    let len = build_dhcpv4_reply(DHCPNAK, &req, &pool, [0; 4], 0, out)?;
                    self.naks_sent = self.naks_sent.saturating_add(1);
                    return Some(DhcpReplyMeta {
                        len,
                        dst_ip: [255, 255, 255, 255],
                        yiaddr: [0; 4],
                        msg_type: DHCPNAK,
                        vlan_id: pool.vlan_id,
                    });
                }
                let idx = self.alloc_slot_for(pool.vlan_id, req.chaddr)?;
                self.entries[idx] = LeaseEntry {
                    used: true,
                    offered: false,
                    declined: false,
                    vlan_id: pool.vlan_id,
                    mac: req.chaddr,
                    ip: target_ip,
                    xid: req.xid,
                    expires_s: now_s.saturating_add(DEFAULT_LEASE_SECS),
                };
                let len = build_dhcpv4_reply(DHCPACK, &req, &pool, target_ip, DEFAULT_LEASE_SECS, out)?;
                self.acks_sent = self.acks_sent.saturating_add(1);
                let dst_ip = reply_dst_ip(&req, target_ip, DHCPACK);
                Some(DhcpReplyMeta {
                    len,
                    dst_ip,
                    yiaddr: target_ip,
                    msg_type: DHCPACK,
                    vlan_id: pool.vlan_id,
                })
            }
            DHCPRELEASE => {
                for e in &mut self.entries {
                    if e.used && !e.declined && e.vlan_id == pool.vlan_id && e.mac == req.chaddr {
                        if req.ciaddr == [0; 4] || req.ciaddr == e.ip {
                            *e = LeaseEntry::empty();
                            self.releases = self.releases.saturating_add(1);
                        }
                    }
                }
                None
            }
            DHCPDECLINE => {
                let conflict = req.requested_ip.unwrap_or(req.ciaddr);
                for e in &mut self.entries {
                    if e.used && e.vlan_id == pool.vlan_id && e.mac == req.chaddr {
                        *e = LeaseEntry::empty();
                    }
                }
                if pool.in_pool(conflict) {
                    if let Some(slot) = self.entries.iter_mut().find(|e| !e.used) {
                        *slot = LeaseEntry {
                            used: true,
                            offered: false,
                            declined: true,
                            vlan_id: pool.vlan_id,
                            mac: [0; 6],
                            ip: conflict,
                            xid: 0,
                            expires_s: now_s.saturating_add(DECLINE_HOLD_SECS),
                        };
                    }
                }
                self.declines = self.declines.saturating_add(1);
                None
            }
            DHCPINFORM => {
                let len = build_dhcpv4_reply(DHCPACK, &req, &pool, [0; 4], 0, out)?;
                self.acks_sent = self.acks_sent.saturating_add(1);
                let dst_ip = if req.ciaddr != [0; 4] { req.ciaddr } else { [255, 255, 255, 255] };
                Some(DhcpReplyMeta {
                    len,
                    dst_ip,
                    yiaddr: [0; 4],
                    msg_type: DHCPACK,
                    vlan_id: pool.vlan_id,
                })
            }
            _ => None,
        }
    }
}

fn reply_dst_ip(req: &DhcpRequest, _yiaddr: [u8; 4], msg_type: u8) -> [u8; 4] {
    if msg_type == DHCPNAK || (req.flags & 0x8000) != 0 {
        return [255, 255, 255, 255];
    }
    if req.ciaddr != [0; 4] {
        req.ciaddr
    } else {
        // Use limited broadcast for initial unconfigured clients so L2 reception works pre-ARP.
        [255, 255, 255, 255]
    }
}

/// Build an RFC 2131/2132 DHCPv4 `BOOTREPLY` (`OFFER`, `ACK`, or `NAK`) padded to at least 300 bytes
/// and capped at `MAX_DHCP_REPLY` (`512` B).
pub fn build_dhcpv4_reply(
    msg_type: u8,
    req: &DhcpRequest,
    pool: &SubnetPool,
    yiaddr: [u8; 4],
    lease_s: u32,
    out: &mut [u8],
) -> Option<usize> {
    if out.len() < MIN_BOOTP_REPLY_LEN {
        return None;
    }
    let cap = out.len().min(MAX_DHCP_REPLY);
    out[..cap].fill(0);
    out[0] = BOOTREPLY;
    out[1] = HTYPE_ETHERNET;
    out[2] = HLEN_ETHERNET;
    out[4..8].copy_from_slice(&req.xid.to_be_bytes());
    out[10..12].copy_from_slice(&req.flags.to_be_bytes());
    if msg_type != DHCPNAK {
        out[12..16].copy_from_slice(&req.ciaddr);
        out[16..20].copy_from_slice(&yiaddr);
        out[20..24].copy_from_slice(&pool.gw_ip);
    }
    out[24..28].copy_from_slice(&req.giaddr);
    out[28..34].copy_from_slice(&req.chaddr);
    out[236..240].copy_from_slice(&DHCP_MAGIC_COOKIE);

    let mut pos = 240usize;
    let push_opt = |buf: &mut [u8], p: &mut usize, code: u8, val: &[u8]| -> Option<()> {
        let need = 2 + val.len();
        if *p + need + 1 > cap || val.len() > 255 {
            return None;
        }
        buf[*p] = code;
        buf[*p + 1] = val.len() as u8;
        buf[*p + 2..*p + need].copy_from_slice(val);
        *p += need;
        Some(())
    };

    push_opt(out, &mut pos, OPT_MSG_TYPE, &[msg_type])?;
    push_opt(out, &mut pos, OPT_SERVER_ID, &pool.gw_ip)?;
    if msg_type != DHCPNAK {
        if lease_s > 0 {
            push_opt(out, &mut pos, OPT_LEASE_TIME, &lease_s.to_be_bytes())?;
            push_opt(out, &mut pos, OPT_RENEWAL_T1, &(lease_s / 2).to_be_bytes())?;
            push_opt(out, &mut pos, OPT_REBIND_T2, &((lease_s * 7) / 8).to_be_bytes())?;
        }
        push_opt(out, &mut pos, OPT_SUBNET_MASK, &pool.mask)?;
        push_opt(out, &mut pos, OPT_ROUTER, &pool.gw_ip)?;
        push_opt(out, &mut pos, OPT_DNS, &pool.dns_ip)?;
        push_opt(out, &mut pos, OPT_DOMAIN_NAME, b"afrisovera.local")?;
    }
    out[pos] = OPT_END;
    pos += 1;

    Some(pos.max(MIN_BOOTP_REPLY_LEN))
}

/// Derive a deterministic `/64` SLAAC prefix for `vlan_id` from an upstream `/56` `AfriLink` `DHCPv6 IA_PD` prefix.
pub fn derive_vlan_slaac_prefix(pd_prefix: &[u8; 16], pd_len: u8, vlan_id: u16) -> Option<[u8; 16]> {
    if pd_len == 0 || pd_len > 64 {
        return None;
    }
    let vid = if vlan_id == 0 { VLAN_LAN } else { vlan_id };
    let subnet_id: u8 = match vid {
        VLAN_LAN | VLAN_TRUSTED_ALT => 0x00,
        VLAN_GUEST => 0x14,
        VLAN_IOT => 0x1E,
        v if v <= 0xFF => v as u8,
        _ => return None,
    };
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&pd_prefix[..8]);
    if pd_len <= 56 {
        out[7] = subnet_id;
    }
    Some(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RaConfig {
    pub router_mac: [u8; 6],
    pub prefix: [u8; 16],
    pub prefix_len: u8,
    pub rdnss: Option<[u8; 16]>,
    pub router_lifetime_s: u16,
    pub valid_lifetime_s: u32,
    pub preferred_lifetime_s: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedRa {
    pub cur_hop_limit: u8,
    pub flags: u8,
    pub router_lifetime_s: u16,
    pub slla_mac: Option<[u8; 6]>,
    pub prefix: Option<[u8; 16]>,
    pub prefix_len: u8,
    pub rdnss: Option<[u8; 16]>,
}

/// Build an RFC 4861 ICMPv6 Router Advertisement payload (`type = 134`, `code = 0`, `checksum = 0` for L3/kernel fill).
pub fn build_router_advertisement(cfg: &RaConfig, out: &mut [u8]) -> Option<usize> {
    if cfg.prefix_len != 64 {
        return None;
    }
    let need = 16 + 8 + 32 + if cfg.rdnss.is_some() { 24 } else { 0 };
    if out.len() < need {
        return None;
    }
    out[..need].fill(0);
    // ICMPv6 RA fixed header (16 bytes).
    out[0] = ICMPV6_RA_TYPE;
    out[1] = 0;
    out[4] = 64; // Cur Hop Limit
    out[5] = 0x00; // SLAAC autonomous without stateful M/O required
    out[6..8].copy_from_slice(&cfg.router_lifetime_s.to_be_bytes());

    let mut pos = 16usize;
    // Option 1: Source Link-Layer Address (8 bytes = 1 unit).
    out[pos] = ICMPV6_OPT_SLLA;
    out[pos + 1] = 1;
    out[pos + 2..pos + 8].copy_from_slice(&cfg.router_mac);
    pos += 8;

    // Option 3: Prefix Information (32 bytes = 4 units).
    out[pos] = ICMPV6_OPT_PREFIX_INFO;
    out[pos + 1] = 4;
    out[pos + 2] = cfg.prefix_len;
    out[pos + 3] = 0xC0; // L (on-link) + A (autonomous address-configuration)
    out[pos + 4..pos + 8].copy_from_slice(&cfg.valid_lifetime_s.to_be_bytes());
    out[pos + 8..pos + 12].copy_from_slice(&cfg.preferred_lifetime_s.to_be_bytes());
    out[pos + 16..pos + 32].copy_from_slice(&cfg.prefix);
    pos += 32;

    // Option 25: Recursive DNS Server (24 bytes = 3 units).
    if let Some(dns) = cfg.rdnss {
        out[pos] = ICMPV6_OPT_RDNSS;
        out[pos + 1] = 3;
        out[pos + 4..pos + 8].copy_from_slice(&cfg.valid_lifetime_s.to_be_bytes());
        out[pos + 8..pos + 24].copy_from_slice(&dns);
        pos += 24;
    }

    Some(pos)
}

/// Strictly parse an RFC 4861 ICMPv6 Router Advertisement payload (`type == 134, code == 0`).
pub fn parse_router_advertisement(icmpv6: &[u8]) -> Option<ParsedRa> {
    if icmpv6.len() < 16 || icmpv6.len() > 512 {
        return None;
    }
    if icmpv6[0] != ICMPV6_RA_TYPE || icmpv6[1] != 0 {
        return None;
    }
    let cur_hop_limit = icmpv6[4];
    let flags = icmpv6[5];
    let router_lifetime_s = u16::from_be_bytes([icmpv6[6], icmpv6[7]]);

    let mut slla_mac = None;
    let mut prefix = None;
    let mut prefix_len = 0u8;
    let mut rdnss = None;

    let mut pos = 16usize;
    let mut steps = 0usize;
    while pos < icmpv6.len() {
        steps += 1;
        if steps > 32 || pos + 2 > icmpv6.len() {
            return None;
        }
        let opt_type = icmpv6[pos];
        let opt_units = icmpv6[pos + 1] as usize;
        if opt_units == 0 {
            return None;
        }
        let opt_bytes = opt_units.checked_mul(8)?;
        let end = pos.checked_add(opt_bytes)?;
        if end > icmpv6.len() {
            return None;
        }
        match opt_type {
            ICMPV6_OPT_SLLA if opt_bytes >= 8 => {
                slla_mac = Some([
                    icmpv6[pos + 2],
                    icmpv6[pos + 3],
                    icmpv6[pos + 4],
                    icmpv6[pos + 5],
                    icmpv6[pos + 6],
                    icmpv6[pos + 7],
                ]);
            }
            ICMPV6_OPT_PREFIX_INFO if opt_bytes == 32 => {
                prefix_len = icmpv6[pos + 2];
                let mut p = [0u8; 16];
                p.copy_from_slice(&icmpv6[pos + 16..pos + 32]);
                prefix = Some(p);
            }
            ICMPV6_OPT_RDNSS if opt_bytes >= 24 => {
                let mut d = [0u8; 16];
                d.copy_from_slice(&icmpv6[pos + 8..pos + 24]);
                rdnss = Some(d);
            }
            _ => {}
        }
        pos = end;
    }

    Some(ParsedRa {
        cur_hop_limit,
        flags,
        router_lifetime_s,
        slla_mac,
        prefix,
        prefix_len,
        rdnss,
    })
}
