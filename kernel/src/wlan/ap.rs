//! AfriSpot clean-room WPA2-PSK (RSN AES-128-CCMP) SoftAP authenticator (IEEE 802.11-2020 12.7.6).
//! Strictly non-DFS 2.4 GHz channels {1, 6, 11}; zero WPA3-SAE (held for W9 p256); zero `unsafe`.
//! Imports only `wlan::{crypto, ccmp, eapol, frame, llc}` so `wifi-crypto` confinement holds.
#![allow(dead_code)]

use super::ccmp::{self, Replay, TxPn};
use super::crypto::{self, Secret};
use super::eapol::{
    self, KI_ACK, KI_ENCRYPTED, KI_ERROR, KI_INSTALL, KI_MIC, KI_PAIRWISE, KI_REQUEST, KI_SECURE,
    KI_VERSION_2,
};
use super::frame::{
    parse_header, Mac, BROADCAST, ST_ASSOC_REQ, ST_ASSOC_RESP, ST_AUTH, ST_BEACON, ST_DEAUTH,
    ST_DISASSOC, ST_PROBE_REQ, ST_PROBE_RESP, TYPE_DATA, TYPE_MGMT,
};
use super::llc::{ETHERTYPE_EAPOL, ETH_HDR, SNAP_LEN};

pub const MAX_AP_STAS: usize = 8;
pub const ALLOWED_AP_CHANNELS: [u8; 3] = [1, 6, 11];
const RSN_WPA2_CCMP: [u8; 20] = [
    1, 0, 0, 0x0F, 0xAC, 4, 1, 0, 0, 0x0F, 0xAC, 4, 1, 0, 0, 0x0F, 0xAC, 2, 0x0C, 0,
];
const RFC1042_SNAP: [u8; 6] = [0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00];
const FRAME_MAX: usize = 2048;

/// Only non-DFS 2.4 GHz channels {1, 6, 11} are permitted for SoftAP mode.
pub fn is_allowed_ap_channel(ch: u8) -> bool {
    matches!(ch, 1 | 6 | 11)
}

#[derive(Clone, Copy, Default)]
pub struct ApStats {
    pub tx_frames: u32,
    pub rx_frames: u32,
    pub tx_ok: u32,
    pub rx_ok: u32,
    pub bad_mic: u32,
    pub replays: u32,
    pub unprotected_drops: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ApHsState {
    Idle,
    M1Sent,
    M3Sent,
    Authorized,
}

pub struct ApSta {
    pub used: bool,
    pub mac: Mac,
    pub aid: u16,
    pub associated: bool,
    pub authorized: bool,
    pub hs_state: ApHsState,
    pub alloc_seq: u64,
    pub anonce: [u8; 32],
    pub replay: u64,
    pub ptk: Secret<48>,
    pub tx_pn: TxPn,
    pub rx_replay: Replay,
}

impl ApSta {
    pub const fn empty() -> Self {
        Self {
            used: false,
            mac: [0; 6],
            aid: 0,
            associated: false,
            authorized: false,
            hs_state: ApHsState::Idle,
            alloc_seq: 0,
            anonce: [0; 32],
            replay: 0,
            ptk: Secret::zero(),
            tx_pn: TxPn::new(),
            rx_replay: Replay::new(),
        }
    }

    pub fn wipe(&mut self) {
        self.ptk.wipe();
        crypto::wipe(&mut self.anonce);
        self.used = false;
        self.mac = [0; 6];
        self.aid = 0;
        self.associated = false;
        self.authorized = false;
        self.hs_state = ApHsState::Idle;
        self.alloc_seq = 0;
        self.replay = 0;
        self.tx_pn = TxPn::new();
        self.rx_replay = Replay::new();
    }

    pub fn holds_secrets(&self) -> bool {
        self.ptk.0.iter().any(|&b| b != 0) || self.anonce.iter().any(|&b| b != 0)
    }
}

pub struct ApHost {
    pub active: bool,
    pub bssid: Mac,
    pub ssid: [u8; 32],
    pub ssid_len: usize,
    pub channel: u8,
    pub pmk: Secret<32>,
    pub gtk: Secret<16>,
    pub gtk_id: u8,
    pub gpn: TxPn,
    pub seq: u16,
    pub assoc_seq: u64,
    pub stas: [ApSta; MAX_AP_STAS],
    pub stats: ApStats,
    pub scratch_plain: [u8; FRAME_MAX],
    pub scratch_eth: [u8; FRAME_MAX],
    pub scratch_enc: [u8; FRAME_MAX],
    pub scratch_f: [u8; FRAME_MAX],
}

impl ApHost {
    pub const fn new() -> Self {
        Self {
            active: false,
            bssid: [0; 6],
            ssid: [0; 32],
            ssid_len: 0,
            channel: 0,
            pmk: Secret::zero(),
            gtk: Secret::zero(),
            gtk_id: 1,
            gpn: TxPn::new(),
            seq: 0,
            assoc_seq: 0,
            stas: [
                ApSta::empty(),
                ApSta::empty(),
                ApSta::empty(),
                ApSta::empty(),
                ApSta::empty(),
                ApSta::empty(),
                ApSta::empty(),
                ApSta::empty(),
            ],
            stats: ApStats {
                tx_frames: 0,
                rx_frames: 0,
                tx_ok: 0,
                rx_ok: 0,
                bad_mic: 0,
                replays: 0,
                unprotected_drops: 0,
            },
            scratch_plain: [0; FRAME_MAX],
            scratch_eth: [0; FRAME_MAX],
            scratch_enc: [0; FRAME_MAX],
            scratch_f: [0; FRAME_MAX],
        }
    }

    pub fn start(
        &mut self,
        bssid: Mac,
        ssid: &[u8],
        channel: u8,
        pmk: Secret<32>,
        gtk: Secret<16>,
    ) -> Result<(), &'static str> {
        if !is_allowed_ap_channel(channel) {
            return Err("channel refused: only non-DFS 2.4 GHz channels 1, 6, 11 are permitted");
        }
        if ssid.is_empty() || ssid.len() > 32 {
            return Err("invalid SSID length");
        }
        if !crypto::kat_passed() {
            return Err("Wi-Fi crypto selftest has not passed");
        }
        self.stop();
        self.bssid = bssid;
        self.ssid[..ssid.len()].copy_from_slice(ssid);
        self.ssid_len = ssid.len();
        self.channel = channel;
        self.pmk = pmk;
        self.gtk = gtk;
        self.gtk_id = 1;
        self.gpn = TxPn::new();
        self.seq = 0;
        self.active = true;
        Ok(())
    }

    pub fn stop(&mut self) {
        self.active = false;
        self.pmk.wipe();
        self.gtk.wipe();
        crypto::wipe(&mut self.ssid);
        self.ssid_len = 0;
        self.channel = 0;
        self.bssid = [0; 6];
        self.assoc_seq = 0;
        for s in &mut self.stas {
            s.wipe();
        }
        crypto::wipe(&mut self.scratch_plain);
        crypto::wipe(&mut self.scratch_eth);
        crypto::wipe(&mut self.scratch_enc);
        crypto::wipe(&mut self.scratch_f);
    }

    pub fn holds_secrets(&self) -> bool {
        self.pmk.0.iter().any(|&b| b != 0)
            || self.gtk.0.iter().any(|&b| b != 0)
            || self.stas.iter().any(|s| s.holds_secrets())
    }

    pub fn sta_holds_secrets(&self) -> bool {
        self.stas.iter().any(|s| s.holds_secrets())
    }

    pub fn associated_count(&self) -> usize {
        self.stas.iter().filter(|s| s.used && s.authorized).count()
    }

    pub fn has_authorized_sta(&self, mac: &Mac) -> bool {
        self.stas.iter().any(|s| s.used && s.authorized && s.mac == *mac)
    }

    fn next_seq(&mut self) -> u16 {
        self.seq = (self.seq + 1) & 0x0FFF;
        self.seq << 4
    }

    fn build_mgmt(&mut self, subtype: u8, dst: &Mac, body: &[u8], out: &mut [u8]) -> Option<usize> {
        let n = 24usize.checked_add(body.len())?;
        let o = out.get_mut(..n)?;
        o[..24].fill(0);
        o[0] = subtype << 4;
        o[4..10].copy_from_slice(dst);
        o[10..16].copy_from_slice(&self.bssid);
        o[16..22].copy_from_slice(&self.bssid);
        let sc = self.next_seq().to_le_bytes();
        o[22] = sc[0];
        o[23] = sc[1];
        o[24..].copy_from_slice(body);
        Some(n)
    }

    pub fn beacon_frame(&mut self, out: &mut [u8]) -> Option<usize> {
        if !self.active {
            return None;
        }
        let mut b = [0u8; 128];
        let mut n = 8; // timestamp
        b[n..n + 2].copy_from_slice(&100u16.to_le_bytes());
        b[n + 2..n + 4].copy_from_slice(&0x0411u16.to_le_bytes()); // ESS | Privacy | ShortSlot
        n += 4;
        b[n] = 0;
        b[n + 1] = self.ssid_len as u8;
        b[n + 2..n + 2 + self.ssid_len].copy_from_slice(&self.ssid[..self.ssid_len]);
        n += 2 + self.ssid_len;
        b[n..n + 9].copy_from_slice(&[1, 4, 0x82, 0x84, 0x8B, 0x96, 3, 1, self.channel]);
        n += 9;
        b[n] = 48;
        b[n + 1] = RSN_WPA2_CCMP.len() as u8;
        b[n + 2..n + 2 + RSN_WPA2_CCMP.len()].copy_from_slice(&RSN_WPA2_CCMP);
        n += 2 + RSN_WPA2_CCMP.len();
        self.build_mgmt(ST_BEACON, &BROADCAST, &b[..n], out)
    }

    fn find_sta(&mut self, mac: &Mac) -> Option<usize> {
        self.stas.iter().position(|s| s.used && s.mac == *mac)
    }

    fn alloc_sta(&mut self, mac: &Mac) -> Option<usize> {
        let i = if let Some(existing) = self.find_sta(mac) {
            existing
        } else if let Some(free) = self.stas.iter().position(|s| !s.used) {
            free
        } else {
            self.stas
                .iter()
                .enumerate()
                .filter(|(_, s)| s.used && !s.authorized)
                .min_by_key(|(_, s)| s.alloc_seq)
                .map(|(idx, _)| idx)?
        };
        self.stas[i].wipe();
        self.assoc_seq = self.assoc_seq.wrapping_add(1).max(1);
        self.stas[i].used = true;
        self.stas[i].mac = *mac;
        self.stas[i].aid = (i as u16) + 1;
        self.stas[i].alloc_seq = self.assoc_seq;
        Some(i)
    }

    fn send_fromds_plain(
        &mut self,
        dst: &Mac,
        src: &Mac,
        ethertype: u16,
        payload: &[u8],
        out_air: &mut dyn FnMut(&[u8]),
    ) -> bool {
        let n = 24 + SNAP_LEN + payload.len();
        if n > FRAME_MAX {
            return false;
        }
        let sc = self.next_seq().to_le_bytes();
        self.scratch_f[0] = 0x08;
        self.scratch_f[1] = 0x02; // FromDS
        self.scratch_f[2] = 0;
        self.scratch_f[3] = 0;
        self.scratch_f[4..10].copy_from_slice(dst);
        self.scratch_f[10..16].copy_from_slice(&self.bssid);
        self.scratch_f[16..22].copy_from_slice(src);
        self.scratch_f[22] = sc[0];
        self.scratch_f[23] = sc[1];
        self.scratch_f[24..30].copy_from_slice(&RFC1042_SNAP);
        self.scratch_f[30..32].copy_from_slice(&ethertype.to_be_bytes());
        self.scratch_f[32..n].copy_from_slice(payload);
        self.stats.tx_frames += 1;
        out_air(&self.scratch_f[..n]);
        crypto::wipe(&mut self.scratch_f[..n]);
        true
    }

    fn send_eapol_m1(&mut self, idx: usize, anonce: [u8; 32], out_air: &mut dyn FnMut(&[u8])) {
        self.stas[idx].anonce = anonce;
        self.stas[idx].replay = self.stas[idx].replay.wrapping_add(1).max(1);
        self.stas[idx].hs_state = ApHsState::M1Sent;
        let mac = self.stas[idx].mac;
        let replay = self.stas[idx].replay;
        let mut e = [0u8; 256];
        if let Ok(len) = eapol::build(2, KI_VERSION_2 | KI_PAIRWISE | KI_ACK, 16, replay, &anonce, &[], &mut e) {
            let bssid = self.bssid;
            let _ = self.send_fromds_plain(&mac, &bssid, ETHERTYPE_EAPOL, &e[..len], out_air);
        }
        crypto::wipe(&mut e);
    }

    fn send_eapol_m3(&mut self, idx: usize, out_air: &mut dyn FnMut(&[u8])) {
        self.stas[idx].replay = self.stas[idx].replay.wrapping_add(1);
        let mac = self.stas[idx].mac;
        let replay = self.stas[idx].replay;
        let anonce = self.stas[idx].anonce;

        let mut kd = [0u8; 48];
        kd[0] = 48;
        kd[1] = RSN_WPA2_CCMP.len() as u8;
        kd[2..22].copy_from_slice(&RSN_WPA2_CCMP);
        kd[22..30].copy_from_slice(&[0xDD, 22, 0x00, 0x0F, 0xAC, 1, self.gtk_id & 3, 0]);
        kd[30..46].copy_from_slice(&self.gtk.0);
        kd[46] = 0xDD;

        let mut kek = [0u8; 16];
        kek.copy_from_slice(&self.stas[idx].ptk.0[16..32]);
        let mut wrapped = [0u8; 56];
        let wrap_ok = crypto::aes_wrap(&kek, &kd, &mut wrapped).is_ok();
        crypto::wipe(&mut kd);
        crypto::wipe(&mut kek);
        if !wrap_ok {
            return;
        }

        let info = KI_VERSION_2 | KI_PAIRWISE | KI_INSTALL | KI_ACK | KI_MIC | KI_SECURE | KI_ENCRYPTED;
        let mut e = [0u8; 256];
        if let Ok(len) = eapol::build(2, info, 16, replay, &anonce, &wrapped, &mut e) {
            let mic = crypto::hmac_sha1(&self.stas[idx].ptk.0[..16], &[&e[..len]]);
            e[eapol::MIC_AT..eapol::MIC_AT + eapol::MIC_LEN].copy_from_slice(&mic[..16]);
            let bssid = self.bssid;
            let _ = self.send_fromds_plain(&mac, &bssid, ETHERTYPE_EAPOL, &e[..len], out_air);
        }
        crypto::wipe(&mut wrapped);
        crypto::wipe(&mut e);
    }

    fn verify_eapol_mic(kck: &[u8], frame: &[u8], tag: &[u8; 16]) -> bool {
        let mut tmp = [0u8; 512];
        let Some(s) = tmp.get_mut(..frame.len()) else {
            return false;
        };
        s.copy_from_slice(frame);
        s[eapol::MIC_AT..eapol::MIC_AT + eapol::MIC_LEN].fill(0);
        crypto::hmac_sha1_verify(kck, &[s], tag)
    }

    fn handle_eapol(&mut self, sta_mac: &Mac, payload: &[u8], out_air: &mut dyn FnMut(&[u8])) {
        let Some(idx) = self.find_sta(sta_mac) else {
            return;
        };
        let Ok(k) = eapol::parse(payload) else {
            self.stats.bad_mic += 1;
            return;
        };
        if k.replay != self.stas[idx].replay {
            self.stats.replays += 1;
            return;
        }
        if k.version() != KI_VERSION_2
            || !k.has(KI_MIC)
            || !k.has(KI_PAIRWISE)
            || k.has(KI_ACK | KI_INSTALL | KI_ERROR | KI_REQUEST)
        {
            self.stats.bad_mic += 1;
            return;
        }
        if !k.has(KI_SECURE) {
            // Message 2: accepted only in M1Sent or M3Sent, unencrypted, non-zero SNonce, exact WPA2-CCMP RSN IE.
            if !matches!(self.stas[idx].hs_state, ApHsState::M1Sent | ApHsState::M3Sent)
                || k.has(KI_ENCRYPTED)
                || k.nonce == [0u8; 32]
                || k.data.len() != 2 + RSN_WPA2_CCMP.len()
                || k.data[0] != 48
                || k.data[1] != RSN_WPA2_CCMP.len() as u8
                || k.data[2..] != RSN_WPA2_CCMP
            {
                self.stats.bad_mic += 1;
                return;
            }
            let mut d = [0u8; 76];
            let (a1, a2) = if self.bssid < *sta_mac { (&self.bssid, sta_mac) } else { (sta_mac, &self.bssid) };
            let (n1, n2) = if self.stas[idx].anonce < k.nonce {
                (&self.stas[idx].anonce, &k.nonce)
            } else {
                (&k.nonce, &self.stas[idx].anonce)
            };
            d[0..6].copy_from_slice(a1);
            d[6..12].copy_from_slice(a2);
            d[12..44].copy_from_slice(n1);
            d[44..76].copy_from_slice(n2);
            let mut tptk = Secret::<48>::zero();
            let prf_ok = crypto::prf_sha1(&self.pmk.0, b"Pairwise key expansion", &d, &mut tptk.0).is_ok();
            crypto::wipe(&mut d);
            if !prf_ok || !Self::verify_eapol_mic(&tptk.0[..16], k.frame, &k.mic) {
                tptk.wipe();
                self.stats.bad_mic += 1;
                return;
            }
            self.stas[idx].ptk.0 = tptk.0;
            tptk.wipe();
            self.stas[idx].tx_pn = TxPn::new();
            self.stas[idx].rx_replay = Replay::new();
            self.stas[idx].authorized = false;
            self.stas[idx].hs_state = ApHsState::M3Sent;
            self.send_eapol_m3(idx, out_air);
        } else {
            // Message 4: strictly accepted ONLY in M3Sent, unencrypted, empty key data.
            if self.stas[idx].hs_state != ApHsState::M3Sent || k.has(KI_ENCRYPTED) || !k.data.is_empty() {
                self.stats.bad_mic += 1;
                return;
            }
            let mut kck = [0u8; 16];
            kck.copy_from_slice(&self.stas[idx].ptk.0[..16]);
            let ok = Self::verify_eapol_mic(&kck, k.frame, &k.mic);
            crypto::wipe(&mut kck);
            if !ok {
                self.stats.bad_mic += 1;
                return;
            }
            self.stas[idx].replay = self.stas[idx].replay.wrapping_add(1);
            self.stas[idx].hs_state = ApHsState::Authorized;
            self.stas[idx].authorized = true;
        }
    }

    pub fn on_rx(
        &mut self,
        f: &[u8],
        rng_nonce: &mut dyn FnMut(&mut [u8; 32]) -> bool,
        out_air: &mut dyn FnMut(&[u8]),
        out_eth: &mut dyn FnMut(&[u8]),
    ) {
        if !self.active || f.len() > FRAME_MAX {
            return;
        }
        self.stats.rx_frames += 1;
        let Ok(hdr) = parse_header(f) else {
            return;
        };
        if hdr.ftype == TYPE_MGMT {
            if hdr.addr1 != self.bssid && hdr.addr1 != BROADCAST {
                return;
            }
            let sta = hdr.addr2;
            match hdr.subtype {
                ST_PROBE_REQ => {
                    let mut b = [0u8; 128];
                    let mut n = 8;
                    b[n..n + 2].copy_from_slice(&100u16.to_le_bytes());
                    b[n + 2..n + 4].copy_from_slice(&0x0411u16.to_le_bytes());
                    n += 4;
                    b[n] = 0;
                    b[n + 1] = self.ssid_len as u8;
                    b[n + 2..n + 2 + self.ssid_len].copy_from_slice(&self.ssid[..self.ssid_len]);
                    n += 2 + self.ssid_len;
                    b[n..n + 9].copy_from_slice(&[1, 4, 0x82, 0x84, 0x8B, 0x96, 3, 1, self.channel]);
                    n += 9;
                    b[n] = 48;
                    b[n + 1] = RSN_WPA2_CCMP.len() as u8;
                    b[n + 2..n + 2 + RSN_WPA2_CCMP.len()].copy_from_slice(&RSN_WPA2_CCMP);
                    n += 2 + RSN_WPA2_CCMP.len();
                    let mut out = [0u8; 256];
                    if let Some(m) = self.build_mgmt(ST_PROBE_RESP, &sta, &b[..n], &mut out) {
                        out_air(&out[..m]);
                    }
                }
                ST_AUTH => {
                    if hdr.body.len() < 6 {
                        return;
                    }
                    let alg = u16::from_le_bytes([hdr.body[0], hdr.body[1]]);
                    let seq = u16::from_le_bytes([hdr.body[2], hdr.body[3]]);
                    let status = u16::from_le_bytes([hdr.body[4], hdr.body[5]]);
                    let mut out = [0u8; 64];
                    if alg != 0 {
                        let alg_le = alg.to_le_bytes();
                        let body = [alg_le[0], alg_le[1], 2, 0, 13, 0];
                        if let Some(m) = self.build_mgmt(ST_AUTH, &sta, &body, &mut out) {
                            out_air(&out[..m]);
                        }
                        return;
                    }
                    if seq != 1 || status != 0 {
                        return;
                    }
                    if let Some(m) = self.build_mgmt(ST_AUTH, &sta, &[0, 0, 2, 0, 0, 0], &mut out) {
                        out_air(&out[..m]);
                    }
                }
                ST_ASSOC_REQ => {
                    let Some(idx) = self.alloc_sta(&sta) else {
                        return;
                    };
                    self.stas[idx].ptk.wipe();
                    self.stas[idx].hs_state = ApHsState::Idle;
                    self.stas[idx].associated = true;
                    self.stas[idx].authorized = false;
                    self.stas[idx].tx_pn = TxPn::new();
                    self.stas[idx].rx_replay = Replay::new();
                    let aid = self.stas[idx].aid;
                    let aid_le = (0xC000u16 | aid).to_le_bytes();
                    let body = [0x11, 0x04, 0, 0, aid_le[0], aid_le[1], 1, 4, 0x82, 0x84, 0x8B, 0x96];
                    let mut out = [0u8; 64];
                    if let Some(m) = self.build_mgmt(ST_ASSOC_RESP, &sta, &body, &mut out) {
                        out_air(&out[..m]);
                    }
                    let mut anonce = [0u8; 32];
                    if !rng_nonce(&mut anonce) {
                        self.stas[idx].wipe();
                        return;
                    }
                    self.send_eapol_m1(idx, anonce, out_air);
                    crypto::wipe(&mut anonce);
                }
                ST_DISASSOC | ST_DEAUTH => {
                    if let Some(idx) = self.find_sta(&sta) {
                        self.stas[idx].wipe();
                    }
                }
                _ => {}
            }
            return;
        }

        if hdr.ftype != TYPE_DATA || !hdr.to_ds || hdr.from_ds || hdr.addr1 != self.bssid {
            return;
        }
        let sta_mac = hdr.addr2;
        if !hdr.protected {
            let Ok(ph) = parse_header(f) else {
                return;
            };
            if ph.body.len() < SNAP_LEN || ph.body[..6] != RFC1042_SNAP {
                return;
            }
            let ethertype = u16::from_be_bytes([ph.body[6], ph.body[7]]);
            let payload = &ph.body[SNAP_LEN..];
            if ethertype == ETHERTYPE_EAPOL {
                self.handle_eapol(&sta_mac, payload, out_air);
            } else {
                self.stats.unprotected_drops += 1;
            }
            return;
        }

        let Some(idx) = self.find_sta(&sta_mac) else {
            self.stats.unprotected_drops += 1;
            return;
        };
        if !self.stas[idx].authorized || self.stas[idx].hs_state != ApHsState::Authorized {
            self.stats.unprotected_drops += 1;
            return;
        }
        let mut tk = [0u8; 16];
        tk.copy_from_slice(&self.stas[idx].ptk.0[32..48]);
        let dec = ccmp::decrypt(&tk, f, &mut self.scratch_plain);
        crypto::wipe(&mut tk);
        let rx_len = match dec {
            Ok(rx) => {
                if !self.stas[idx].rx_replay.accept(rx.slot, rx.pn) {
                    self.stats.replays += 1;
                    crypto::wipe(&mut self.scratch_plain[..rx.len]);
                    return;
                }
                rx.len
            }
            Err(_) => {
                self.stats.bad_mic += 1;
                crypto::wipe(&mut self.scratch_plain);
                return;
            }
        };

        let Ok(ph) = parse_header(&self.scratch_plain[..rx_len]) else {
            crypto::wipe(&mut self.scratch_plain);
            return;
        };
        if ph.body.len() < SNAP_LEN || ph.body[..6] != RFC1042_SNAP {
            crypto::wipe(&mut self.scratch_plain);
            return;
        }
        let ethertype = u16::from_be_bytes([ph.body[6], ph.body[7]]);
        let payload = &ph.body[SNAP_LEN..];
        let eth_len = ETH_HDR + payload.len();
        if eth_len <= self.scratch_eth.len() {
            self.scratch_eth[0..6].copy_from_slice(&ph.addr3);
            self.scratch_eth[6..12].copy_from_slice(&sta_mac);
            self.scratch_eth[12..14].copy_from_slice(&ethertype.to_be_bytes());
            self.scratch_eth[14..eth_len].copy_from_slice(payload);
            self.stats.rx_ok += 1;
            out_eth(&self.scratch_eth[..eth_len]);
            crypto::wipe(&mut self.scratch_eth[..eth_len]);
        }
        crypto::wipe(&mut self.scratch_plain);
    }

    /// Encrypt and transmit a downstream Ethernet frame onto the SoftAP air interface.
    pub fn tx_eth(&mut self, eth: &[u8], out_air: &mut dyn FnMut(&[u8])) -> bool {
        if !self.active || eth.len() < ETH_HDR || eth.len() > 1600 {
            return false;
        }
        let mut dst = [0u8; 6];
        let mut src = [0u8; 6];
        dst.copy_from_slice(&eth[0..6]);
        src.copy_from_slice(&eth[6..12]);
        let et = u16::from_be_bytes([eth[12], eth[13]]);
        let payload = &eth[ETH_HDR..];

        let plen = 24 + SNAP_LEN + payload.len();
        if plen + ccmp::CCMP_HDR + ccmp::MIC_LEN > FRAME_MAX {
            return false;
        }
        let sc = self.next_seq().to_le_bytes();
        self.scratch_plain[0] = 0x08;
        self.scratch_plain[1] = 0x02; // FromDS
        self.scratch_plain[2] = 0;
        self.scratch_plain[3] = 0;
        self.scratch_plain[4..10].copy_from_slice(&dst);
        self.scratch_plain[10..16].copy_from_slice(&self.bssid);
        self.scratch_plain[16..22].copy_from_slice(&src);
        self.scratch_plain[22] = sc[0];
        self.scratch_plain[23] = sc[1];
        self.scratch_plain[24..30].copy_from_slice(&RFC1042_SNAP);
        self.scratch_plain[30..32].copy_from_slice(&et.to_be_bytes());
        self.scratch_plain[32..plen].copy_from_slice(payload);

        let group = (dst[0] & 1) != 0;
        let (mut key, keyid, pn_opt) = if group {
            if self.associated_count() == 0 {
                crypto::wipe(&mut self.scratch_plain[..plen]);
                return false;
            }
            (self.gtk.0, self.gtk_id & 3, self.gpn.take())
        } else {
            let Some(idx) = self.stas.iter().position(|s| s.used && s.authorized && s.mac == dst) else {
                crypto::wipe(&mut self.scratch_plain[..plen]);
                return false;
            };
            let mut tk = [0u8; 16];
            tk.copy_from_slice(&self.stas[idx].ptk.0[32..48]);
            (tk, 0, self.stas[idx].tx_pn.take())
        };
        let Some(pn) = pn_opt else {
            crypto::wipe(&mut key);
            crypto::wipe(&mut self.scratch_plain[..plen]);
            return false;
        };
        let ok = match ccmp::encrypt(&key, keyid, pn, &self.scratch_plain[..plen], &mut self.scratch_enc) {
            Ok(n) => {
                self.stats.tx_frames += 1;
                self.stats.tx_ok += 1;
                out_air(&self.scratch_enc[..n]);
                crypto::wipe(&mut self.scratch_enc[..n]);
                true
            }
            Err(_) => false,
        };
        crypto::wipe(&mut key);
        crypto::wipe(&mut self.scratch_plain[..plen]);
        ok
    }
}
