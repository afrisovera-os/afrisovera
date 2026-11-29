//! The Intel 7000-series Wi-Fi chip's commands for W6, built as plain bytes: pure code over slices, no registers, so
//! every builder runs in the host tests (wlan-crypto/tests/iwmcmd.rs). Facts from the published OpenBSD iwm driver
//! (if_iwm.c v1.419, if_iwmreg.h v1.70, if_iwmvar.h; ISC), read for facts only and written down in the notes folder's
//! WIFI_W6_REFERENCE.md. Little endian throughout.
//!
//! The scan is passive (the architect's W6 verdict, Q1): the request asks the firmware to listen on every channel and
//! never to send a probe. `lmac_scan_is_passive` checks the bytes this file builds, and the host test runs it on both
//! firmware files' settings.
#![allow(dead_code)]

/// The command queue: 0 when the firmware sets DQA_SUPPORT (capability 12, both 7265 files do), 9 otherwise. The
/// reference chooses it at every firmware load (iwm_load_ucode_wait_alive).
pub const CAPA_DQA_SUPPORT: u32 = 12;
pub const CAPA_LAR_SUPPORT: u32 = 1;
pub const CAPA_UMAC_SCAN: u32 = 2;
pub const CAPA_BINDING_CDB_SUPPORT: u32 = 39;
pub const CAPA_DYNAMIC_QUOTA: u32 = 44;
pub const CAPA_LAR_SUPPORT_V3: u32 = 73;
pub const CAPA_CT_KILL_BY_FW: u32 = 74;
pub const API_WIFI_MCC_UPDATE: u32 = 9;
pub const API_STA_TYPE: u32 = 30;
pub const API_QUOTA_LOW_LATENCY: u32 = 38;
pub const UCODE_TLV_FLAGS_DW_BC_TABLE: u32 = 1 << 4;
pub const DQA_CMD_QUEUE: u32 = 0;
pub const OLD_CMD_QUEUE: u32 = 9;
pub const DQA_AUX_QUEUE: u32 = 1;
pub const OLD_AUX_QUEUE: u32 = 15;
pub const DQA_MIN_MGMT_QUEUE: u32 = 5;
pub const TX_FIFO_BE: u8 = 1;
pub const TID_NON_QOS: u8 = 0;
pub const STATION_ID: u8 = 0;
pub const FW_CTXT_INVALID: u32 = 0xFFFF_FFFF;
pub const MAX_QUOTA: u32 = 128;
pub const ACTION_ADD: u32 = 1;
pub const ACTION_MODIFY: u32 = 2;
pub const ACTION_REMOVE: u32 = 3;
pub const TB0_SIZE: usize = 16;

pub fn command_queue(dqa: bool) -> u32 {
    if dqa {
        DQA_CMD_QUEUE
    } else {
        OLD_CMD_QUEUE
    }
}

pub fn aux_queue(dqa: bool) -> u32 {
    if dqa {
        DQA_AUX_QUEUE
    } else {
        OLD_AUX_QUEUE
    }
}

/// One transmit descriptor (128 bytes) into a ring, only when the ring is the command queue's (the architect's W6
/// proof: the driver never queues anything on the scan station's queue, or on any other). Every descriptor the
/// driver writes goes through here. False, and nothing written, otherwise.
pub const TFD_LEN: usize = 128;
pub fn write_tfd(ring: &mut [u8], queue: u32, cmd_queue: u32, idx: usize, tfd: &[u8; TFD_LEN]) -> bool {
    if queue != cmd_queue {
        return false;
    }
    let Some(slot) = idx.checked_mul(TFD_LEN).and_then(|at| ring.get_mut(at..at + TFD_LEN)) else {
        return false;
    };
    slot.copy_from_slice(tfd);
    true
}

/// Write one transmit descriptor to the active data/management TX queue (`data_queue`), refusing `aux` and every other queue.
pub fn write_tfd_tx(ring: &mut [u8], queue: u32, data_queue: u32, idx: usize, tfd: &[u8; TFD_LEN]) -> bool {
    if queue != data_queue || queue == DQA_AUX_QUEUE || queue == OLD_AUX_QUEUE {
        return false;
    }
    let Some(slot) = idx.checked_mul(TFD_LEN).and_then(|at| ring.get_mut(at..at + TFD_LEN)) else {
        return false;
    };
    slot.copy_from_slice(tfd);
    true
}

/// How many descriptors in a ring are not all zero (`wifi diag` prints it for the scan station's ring: 0).
pub fn queued_tfds(ring: &[u8]) -> usize {
    ring.chunks(TFD_LEN).filter(|d| d.iter().any(|&b| b != 0)).count()
}

// ---- command codes ----------------------------------------------------------------------------------------------------
pub const PHY_CONTEXT_CMD: u8 = 0x08;
pub const ADD_STA: u8 = 0x18;
pub const REMOVE_STA: u8 = 0x19;
pub const TX_CMD: u8 = 0x1C;
pub const SCD_QUEUE_CFG: u8 = 0x1D;
pub const TXPATH_FLUSH: u8 = 0x1E;
pub const MAC_CONTEXT_CMD: u8 = 0x28;
pub const TIME_EVENT_CMD: u8 = 0x29;
pub const BINDING_CONTEXT_CMD: u8 = 0x2B;
pub const TIME_QUOTA_CMD: u8 = 0x2C;
pub const LQ_CMD: u8 = 0x4E;
pub const SCAN_OFFLOAD_REQUEST_CMD: u8 = 0x51;
pub const SCAN_OFFLOAD_ABORT_CMD: u8 = 0x52;
pub const PHY_DB_CMD: u8 = 0x6C;
pub const POWER_TABLE_CMD: u8 = 0x77;
pub const REPLY_THERMAL_MNG_BACKOFF: u8 = 0x7E;
pub const MAC_PM_POWER_TABLE: u8 = 0xA9;
pub const MCC_UPDATE_CMD: u8 = 0xC8;
pub const MCAST_FILTER_CMD: u8 = 0xD0;
pub const REPLY_SF_CFG_CMD: u8 = 0xD1;
pub const REPLY_BEACON_FILTERING_CMD: u8 = 0xD2;
/// Groups of the wide commands: (group, opcode).
pub const DQA_ENABLE: (u8, u8) = (0x5, 0x00);
pub const TEMP_REPORTING_THRESHOLDS: (u8, u8) = (0x4, 0x04);

/// (A legacy command's 4-byte header is iwm_rx::command.) A wide command (a group other than 0): an 8-byte header (opcode, group, idx, qid, the payload length as u16,
/// reserved, version 0), then the payload.
pub fn command_wide(group: u8, opcode: u8, idx: u8, qid: u8, payload: &[u8], out: &mut [u8]) -> Option<usize> {
    let len = u16::try_from(payload.len()).ok()?;
    let n = 8 + payload.len();
    let o = out.get_mut(..n)?;
    let l = len.to_le_bytes();
    o[..8].copy_from_slice(&[opcode, group, idx, qid, l[0], l[1], 0, 0]);
    o[8..].copy_from_slice(payload);
    Some(n)
}

// ---- the setup after the REGULAR image's ALIVE ------------------------------------------------------------------------

/// DQA_ENABLE: the command queue's number.
pub fn dqa_enable(cmd_queue: u32) -> [u8; 4] {
    cmd_queue.to_le_bytes()
}

/// PHY_DB: one calibration section back to the firmware: its type, its length, its bytes. Into `out`; its length.
pub fn phy_db(kind: u16, data: &[u8], out: &mut [u8]) -> Option<usize> {
    let len = u16::try_from(data.len()).ok()?;
    let n = 4 + data.len();
    let o = out.get_mut(..n)?;
    o[..2].copy_from_slice(&kind.to_le_bytes());
    o[2..4].copy_from_slice(&len.to_le_bytes());
    o[4..].copy_from_slice(data);
    Some(n)
}

/// The calibration section types the INIT run hands over, and the order they go back in.
pub const PHY_DB_CFG: u16 = 1;
pub const PHY_DB_CALIB_NCH: u16 = 2;
pub const PHY_DB_CALIB_CHG_PAPD: u16 = 4;
pub const PHY_DB_CALIB_CHG_TXP: u16 = 5;

/// POWER_TABLE: keep the card awake (CAM, flags = 0, no device power save).
pub fn power_table() -> [u8; 4] {
    [0, 0, 0, 0]
}

/// Minimum RX frames a finished scan must hear before `iwm` treats the radio as deaf.
pub const SCAN_HEAL_MIN_FRAMES: u32 = 20;
/// Cooldown between automatic scan self-heals (60 seconds).
pub const SCAN_HEAL_COOLDOWN_MS: u64 = 60_000;

/// Cooldown gate and counters for automatic scan self-heal when a finished scan hears almost nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScanHealGate {
    pub last_heal_ms: Option<u64>,
    pub count: u32,
    pub last_frames: u32,
}

impl ScanHealGate {
    pub const fn new() -> Self {
        Self { last_heal_ms: None, count: 0, last_frames: 0 }
    }

    /// Return true once per finished disconnected scan below `SCAN_HEAL_MIN_FRAMES`, rate-limited to `SCAN_HEAL_COOLDOWN_MS`.
    pub fn should_heal(&mut self, finished: bool, connected: bool, frames: u32, now_ms: u64) -> bool {
        if !finished || connected || frames >= SCAN_HEAL_MIN_FRAMES {
            return false;
        }
        if let Some(prev) = self.last_heal_ms {
            if now_ms.saturating_sub(prev) < SCAN_HEAL_COOLDOWN_MS {
                return false;
            }
        }
        self.last_heal_ms = Some(now_ms);
        self.count = self.count.saturating_add(1);
        self.last_frames = frames;
        true
    }
}

/// SCD_QUEUE_CFG (DQA): queue `qid` on for station `sta`, FIFO `fifo`, TID `tid`, no aggregation, window 64,
/// sequence 0.
pub fn scd_queue_cfg(sta: u8, qid: u8, fifo: u8, tid: u8) -> [u8; 12] {
    [0, sta, tid, qid, 1, 0, fifo, 64, 0, 0, 0, 0]
}
pub const TX_FIFO_MCAST: u8 = 5;
pub const MAX_TID_COUNT: u8 = 8;

/// ADD_STA in its version-7 size (neither 7265 file sets API STA_TYPE): the auxiliary station the firmware scans with,
/// on MAC index 4 (AUX, colour 0), every TID's transmit off, its one queue `qid`.
pub const ADD_STA_V7_LEN: usize = 44;
pub const MAC_INDEX_AUX: u32 = 4;
pub fn add_aux_sta(sta: u8, qid: u32) -> [u8; ADD_STA_V7_LEN] {
    let mut c = [0u8; ADD_STA_V7_LEN];
    c[2..4].copy_from_slice(&0xFFFFu16.to_le_bytes()); // tid_disable_tx
    c[4..8].copy_from_slice(&MAC_INDEX_AUX.to_le_bytes()); // mac_id_n_color
    c[16] = sta;
    c[40..44].copy_from_slice(&(1u32 << qid).to_le_bytes()); // tfd_queue_msk
    c
}
/// ADD_STA's reply: a status word, success 1 in its low byte.
pub fn add_sta_ok(reply: &[u8]) -> bool {
    reply.len() >= 4 && reply[0] == 1
}

/// MCC_UPDATE (version 2 size; LAR firmware only): "ZZ", the world, source "get current" (0x10) when the firmware
/// has the WIFI_MCC_UPDATE API, else the old source 0.
pub const MCC_UPDATE_LEN: usize = 28;
pub fn mcc_update(get_current: bool) -> [u8; MCC_UPDATE_LEN] {
    let mut c = [0u8; MCC_UPDATE_LEN];
    c[..2].copy_from_slice(&((b'Z' as u16) << 8 | b'Z' as u16).to_le_bytes());
    c[2] = if get_current { 0x10 } else { 0 };
    c
}
/// MCC_UPDATE's version-3 reply: status, MCC, cap, source, time, geo info, n_channels, then n_channels u32 words. Its
/// length must be exactly that; the channel count.
pub fn mcc_reply_v3(d: &[u8]) -> Option<u32> {
    if d.len() < 16 {
        return None;
    }
    let n = u32::from_le_bytes([d[12], d[13], d[14], d[15]]);
    (d.len() as u64 == 16 + 4 * n as u64).then_some(n)
}

/// TEMP_REPORTING_THRESHOLDS (wide, PHY ops group; CT_KILL_BY_FW firmware only): empty, so the firmware handles
/// critical temperature itself.
pub fn temp_thresholds() -> [u8; 20] {
    [0; 20]
}

/// PHY_CONTEXT ADD (version 1): context `id` (colour 0) on 2.4 GHz channel `channel`, 20 MHz, one chain idle and
/// one active, the given antennas. 36 bytes: id and colour, action 1 (add), apply time 0, TX parameter colour 0, the
/// channel info, the TX chains, the RX chains (valid antennas at bit 1, idle count at 10, active count at 12), then
/// acquisition data and DSP flags 0.
pub const PHY_CONTEXT_LEN: usize = 36;
pub fn phy_context_add(id: u32, channel: u8, rx_ant: u8, tx_ant: u8) -> [u8; PHY_CONTEXT_LEN] {
    phy_context_cmd(id, ACTION_ADD, channel, rx_ant, tx_ant)
}
pub fn phy_context_cmd(id: u32, action: u32, channel: u8, rx_ant: u8, tx_ant: u8) -> [u8; PHY_CONTEXT_LEN] {
    let mut c = [0u8; PHY_CONTEXT_LEN];
    c[0..4].copy_from_slice(&id.to_le_bytes());
    c[4..8].copy_from_slice(&action.to_le_bytes());
    let band = if channel >= 36 { BAND_52 } else { BAND_24 };
    c[16..20].copy_from_slice(&channel_info_v1(channel, band, WIDTH_20, CTRL_POS_1_BELOW));
    c[20..24].copy_from_slice(&(tx_ant as u32).to_le_bytes());
    let rx = (rx_ant as u32) << 1 | 1 << 10 | 1 << 12;
    c[24..28].copy_from_slice(&rx.to_le_bytes());
    c
}
pub const BAND_52: u8 = 0;
pub const BAND_24: u8 = 1;
pub const WIDTH_20: u8 = 0;
pub const CTRL_POS_1_BELOW: u8 = 0;
/// The 4-byte channel info of version 1 (the byte order is the reference's iwm_fw_channel_info_v1; WIFI_W6_REFERENCE.md).
pub fn channel_info_v1(channel: u8, band: u8, width: u8, ctrl_pos: u8) -> [u8; 4] {
    [band, channel, width, ctrl_pos]
}

// ---- the passive LMAC scan --------------------------------------------------------------------------------------------

pub const LMAC_FIXED: usize = 764;
pub const LMAC_CHANNEL: usize = 12;
pub const PROBE_V1: usize = 4 + 8 + 4 + 512;
/// The request's whole size for a firmware that scans `n_scan_channels` channels at most (TLV 31; 40 on both 7265
/// files).
pub fn lmac_scan_len(n_scan_channels: usize) -> usize {
    LMAC_FIXED + LMAC_CHANNEL * n_scan_channels + PROBE_V1
}

pub const LMAC_FLAG_PASS_ALL: u32 = 1 << 0;
pub const LMAC_FLAG_PASSIVE: u32 = 1 << 1;
pub const LMAC_FLAG_PRE_CONNECTION: u32 = 1 << 2;
pub const LMAC_FLAG_ITER_COMPLETE: u32 = 1 << 3;
pub const LMAC_FLAG_EXTENDED_DWELL: u32 = 1 << 7;
pub const CHANNEL_PARTIAL: u32 = 1 << 28;
/// Channel flag bits 1 to 20 each name a directed SSID; a passive scan has none.
pub const CHANNEL_SSID_BITS: u32 = 0x001F_FFFE;
const DIRECT_SCAN: core::ops::Range<usize> = 56..736;

/// What the scan request needs from the chip and the NVM.
pub struct ScanSetup<'a> {
    /// The channels to listen on (valid in the NVM), at most `n_scan_channels`.
    pub channels: &'a [u8],
    pub n_scan_channels: usize,
    pub tx_ant: u8,
    pub rx_ant: u8,
    pub band_5ghz: bool,
    pub aux_sta: u8,
}

/// SCAN_OFFLOAD_REQUEST, passive: listen 110 ms on each channel, one pass, no SSID, no probe template. Into `out`;
/// its length, or None if `out` is short or there are more channels than the firmware takes.
pub fn lmac_scan(s: &ScanSetup, out: &mut [u8]) -> Option<usize> {
    let n = lmac_scan_len(s.n_scan_channels);
    if s.channels.len() > s.n_scan_channels || s.channels.is_empty() {
        return None;
    }
    let r = out.get_mut(..n)?;
    r.fill(0);
    r[4] = s.channels.len() as u8;
    r[5] = 10; // active dwell (unused: nothing is active)
    r[6] = 110; // passive dwell, ms
    r[7] = 44; // fragmented
    r[8] = 90; // extended
    let rx = s.rx_ant as u16;
    let chain = rx << 1 | rx << 7 | rx << 4 | 1;
    r[10..12].copy_from_slice(&chain.to_le_bytes());
    let flags = LMAC_FLAG_PASS_ALL | LMAC_FLAG_ITER_COMPLETE | LMAC_FLAG_EXTENDED_DWELL | LMAC_FLAG_PASSIVE;
    r[12..16].copy_from_slice(&flags.to_le_bytes());
    let bands: u32 = 1; // 2.4 GHz is 1; 5 GHz is 0 in this field, so the OR adds nothing
    r[24..28].copy_from_slice(&bands.to_le_bytes());
    r[28..32].copy_from_slice(&((1u32 << 2) | (1 << 6)).to_le_bytes()); // accept group frames and beacons
    // the two transmit settings the firmware wants filled even when it sends nothing: 6 Mb/s, one antenna
    let ant = (0..3).find(|i| s.tx_ant & (1 << i) != 0).unwrap_or(0);
    let rate: u32 = 13 | ((1u32 << ant) << 14);
    for t in 0..2 {
        let at = 32 + 12 * t;
        r[at..at + 4].copy_from_slice(&((1u32 << 13) | (1 << 12)).to_le_bytes());
        r[at + 4..at + 8].copy_from_slice(&rate.to_le_bytes());
        r[at + 8] = s.aux_sta;
    }
    r[736..740].copy_from_slice(&2u32.to_le_bytes()); // priority high
    r[740..744].copy_from_slice(&1u32.to_le_bytes()); // one iteration
    r[750] = 1; // schedule 0: one iteration
    r[751] = 1; //             full scan every time
    r[758..760].copy_from_slice(&1u16.to_le_bytes()); // EBS off on both channel options
    r[762..764].copy_from_slice(&1u16.to_le_bytes());
    let _ = s.band_5ghz; // the 5 GHz channels are in `channels` when the NVM allows them
    for (i, &ch) in s.channels.iter().enumerate() {
        let at = LMAC_FIXED + LMAC_CHANNEL * i;
        r[at..at + 4].copy_from_slice(&CHANNEL_PARTIAL.to_le_bytes());
        r[at + 4..at + 6].copy_from_slice(&(ch as u16).to_le_bytes());
        r[at + 6..at + 8].copy_from_slice(&1u16.to_le_bytes());
    }
    // the probe template stays all zero: no segment, no bytes
    Some(n)
}

/// The architect's passive proof on the bytes: the PASSIVE flag set and PRE_CONNECTION clear, every directed SSID
/// entry zero, no channel naming an SSID, and the probe template (segments and buffer) all zero.
pub fn lmac_scan_is_passive(r: &[u8], n_scan_channels: usize) -> bool {
    if r.len() != lmac_scan_len(n_scan_channels) {
        return false;
    }
    let flags = u32::from_le_bytes([r[12], r[13], r[14], r[15]]);
    if flags & LMAC_FLAG_PASSIVE == 0 || flags & LMAC_FLAG_PRE_CONNECTION != 0 {
        return false;
    }
    if r[DIRECT_SCAN].iter().any(|&b| b != 0) {
        return false;
    }
    let n = r[4] as usize;
    if n > n_scan_channels {
        return false;
    }
    for i in 0..n {
        let at = LMAC_FIXED + LMAC_CHANNEL * i;
        let f = u32::from_le_bytes([r[at], r[at + 1], r[at + 2], r[at + 3]]);
        if f & CHANNEL_SSID_BITS != 0 {
            return false;
        }
    }
    let probe = LMAC_FIXED + LMAC_CHANNEL * n_scan_channels;
    r[probe..].iter().all(|&b| b == 0)
}

// ---- W7: association, TX queue configuration, and frame TX builders ---------------------------------------------------

pub const MAC_CTX_LEN: usize = 148;
pub const BINDING_LEN_V1: usize = 24;
pub const BINDING_LEN_CDB: usize = 28;
pub const TIME_EVENT_LEN: usize = 36;
pub const TIME_QUOTA_LEN_V1: usize = 48;
pub const TIME_QUOTA_LEN_V2: usize = 64;
pub const LQ_CMD_LEN: usize = 88;
pub const MCAST_FILTER_LEN: usize = 12;
pub const MAC_POWER_LEN: usize = 40;
pub const TX_PATH_FLUSH_LEN: usize = 8;
pub const SF_CFG_LEN: usize = 92;
pub const BEACON_FILTER_LEN: usize = 44;
pub const TX_CMD_LEN: usize = 56;

/// Beacon/DTIM timing extracted from the AP's beacon and `RX_PHY` timestamp.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AssocTiming {
    pub dtim_period: u8,
    pub dtim_count: u8,
    pub sys_time: u32,
    pub beacon_tsf: u64,
}

/// Reciprocal approximation expected by Intel iwm firmware (`if_iwmreg.h`: `0xFFFFFFFF / v`).
pub fn iwm_reciprocal(v: u32) -> u32 {
    if v == 0 {
        0
    } else {
        0xFFFF_FFFF / v
    }
}

/// `MAC_CONTEXT_CMD` (148 bytes, BSS_STA). Keeps `MAC_FILTER_ACCEPT_GRP | MAC_FILTER_IN_BEACON` (0x44).
pub fn mac_ctx_cmd(
    action: u32,
    node: [u8; 6],
    bssid: [u8; 6],
    channel: u8,
    bi: u16,
    assoc: bool,
    aid: u16,
    short_preamble: bool,
    short_slot: bool,
) -> [u8; MAC_CTX_LEN] {
    mac_ctx_cmd_timed(action, node, bssid, channel, bi, assoc, aid, short_preamble, short_slot, None)
}

pub const MAC_TYPE_BSS_STA: u32 = 5;
pub const MAC_TYPE_AP: u32 = 6;

/// Non-DFS 2.4 GHz hotspot channels permitted for `AfriSpot` SoftAP mode.
pub fn is_allowed_ap_channel(channel: u8) -> bool {
    matches!(channel, 1 | 6 | 11)
}

/// `MAC_CONTEXT_CMD` (148 bytes, `MAC_TYPE_AP = 6`, restricted to non-DFS 2.4 GHz channels 1, 6, 11).
pub fn mac_ap_ctx_cmd(
    action: u32,
    node: [u8; 6],
    bssid: [u8; 6],
    channel: u8,
    bi: u16,
    dtim_period: u8,
) -> Option<[u8; MAC_CTX_LEN]> {
    if !is_allowed_ap_channel(channel) {
        return None;
    }
    let mut c = mac_ctx_cmd_timed(action, node, bssid, channel, bi, false, 0, false, true, None);
    c[8..12].copy_from_slice(&MAC_TYPE_AP.to_le_bytes());
    let bi_val = bi.max(100) as u32;
    let dtim = dtim_period.max(1) as u32;
    c[116..120].copy_from_slice(&bi_val.to_le_bytes());
    c[120..124].copy_from_slice(&iwm_reciprocal(bi_val).to_le_bytes());
    c[124..128].copy_from_slice(&bi_val.saturating_mul(dtim).to_le_bytes());
    c[128..132].copy_from_slice(&iwm_reciprocal(bi_val.saturating_mul(dtim)).to_le_bytes());
    Some(c)
}

/// `MAC_CONTEXT_CMD` (148 bytes, BSS_STA) with optional AP DTIM/TSF timing for stable post-association RX.
pub fn mac_ctx_cmd_timed(
    action: u32,
    node: [u8; 6],
    bssid: [u8; 6],
    channel: u8,
    bi: u16,
    assoc: bool,
    aid: u16,
    short_preamble: bool,
    short_slot: bool,
    timing: Option<AssocTiming>,
) -> [u8; MAC_CTX_LEN] {
    let mut c = [0u8; MAC_CTX_LEN];
    c[4..8].copy_from_slice(&action.to_le_bytes());
    c[8..12].copy_from_slice(&5u32.to_le_bytes()); // BSS_STA
    c[16..22].copy_from_slice(&node);
    c[24..30].copy_from_slice(&bssid);
    let cck: u32 = if channel <= 14 { 0x0F } else { 0 };
    c[32..36].copy_from_slice(&cck.to_le_bytes());
    c[36..40].copy_from_slice(&0x15u32.to_le_bytes());
    if short_preamble && channel <= 14 {
        c[44..48].copy_from_slice(&0x20u32.to_le_bytes());
    }
    if short_slot || channel >= 36 {
        c[48..52].copy_from_slice(&0x10u32.to_le_bytes());
    }
    c[52..56].copy_from_slice(&0x44u32.to_le_bytes()); // IWM_MAC_FILTER_ACCEPT_GRP | IWM_MAC_FILTER_IN_BEACON
    let acs: [(u16, u16, u8, u8, u16); 5] = [
        (15, 1023, 7, 1 << 0, 0),
        (15, 1023, 3, 1 << 1, 0),
        (7, 15, 2, 1 << 2, 94),
        (3, 7, 2, 1 << 3, 47),
        (15, 1023, 3, 1 << 5, 0),
    ];
    for (i, (cmin, cmax, aifsn, fmask, txop)) in acs.into_iter().enumerate() {
        let at = 60 + i * 8;
        c[at..at + 2].copy_from_slice(&cmin.to_le_bytes());
        c[at + 2..at + 4].copy_from_slice(&cmax.to_le_bytes());
        c[at + 4] = aifsn;
        c[at + 5] = fmask;
        c[at + 6..at + 8].copy_from_slice(&txop.to_le_bytes());
    }
    if assoc {
        let bi_val = bi.max(100) as u32;
        let bi_recip = iwm_reciprocal(bi_val);
        let t = timing.unwrap_or_default();
        let dtim_period = t.dtim_period.max(1) as u32;
        let dtim_int = bi_val.saturating_mul(dtim_period);
        let dtim_recip = iwm_reciprocal(dtim_int);
        let dtim_off = (t.dtim_count as u32).saturating_mul(bi_val).saturating_mul(1024);
        c[100..104].copy_from_slice(&1u32.to_le_bytes()); // is_assoc
        c[104..108].copy_from_slice(&t.sys_time.wrapping_add(dtim_off).to_le_bytes()); // dtim_time
        c[108..116].copy_from_slice(&t.beacon_tsf.wrapping_add(dtim_off as u64).to_le_bytes()); // dtim_tsf
        c[116..120].copy_from_slice(&bi_val.to_le_bytes()); // bi
        c[120..124].copy_from_slice(&bi_recip.to_le_bytes()); // bi_reciprocal
        c[124..128].copy_from_slice(&dtim_int.to_le_bytes()); // dtim_interval
        c[128..132].copy_from_slice(&dtim_recip.to_le_bytes()); // dtim_reciprocal
        c[132..136].copy_from_slice(&10u32.to_le_bytes()); // listen_interval
        c[136..140].copy_from_slice(&((aid & 0x3FFF) as u32).to_le_bytes()); // assoc_id
        c[140..144].copy_from_slice(&t.sys_time.to_le_bytes()); // assoc_beacon_arrive_time
    }
    c
}

/// `BINDING_CONTEXT_CMD` (24 bytes v1, 28 bytes CDB).
pub fn binding_cmd(action: u32, phy: u32, mac: u32, cdb: bool, out: &mut [u8; BINDING_LEN_CDB]) -> usize {
    out.fill(0);
    out[0..4].copy_from_slice(&phy.to_le_bytes());
    out[4..8].copy_from_slice(&action.to_le_bytes());
    out[8..12].copy_from_slice(&mac.to_le_bytes());
    out[12..16].copy_from_slice(&FW_CTXT_INVALID.to_le_bytes());
    out[16..20].copy_from_slice(&FW_CTXT_INVALID.to_le_bytes());
    out[20..24].copy_from_slice(&phy.to_le_bytes());
    if cdb { BINDING_LEN_CDB } else { BINDING_LEN_V1 }
}

/// `TIME_EVENT_CMD` (36 bytes): protects auth/assoc dwell on the AP channel (`AGGRESSIVE_ASSOC = 0`), or removes `unique_id`.
pub fn time_event_cmd(action: u32, id_and_color: u32, duration_tu: u32, max_delay_tu: u32, unique_id: u32) -> [u8; TIME_EVENT_LEN] {
    let mut c = [0u8; TIME_EVENT_LEN];
    c[0..4].copy_from_slice(&id_and_color.to_le_bytes());
    c[4..8].copy_from_slice(&action.to_le_bytes());
    let id = if action == ACTION_REMOVE { unique_id } else { 0 };
    c[8..12].copy_from_slice(&id.to_le_bytes());
    c[16..20].copy_from_slice(&max_delay_tu.to_le_bytes());
    c[24..28].copy_from_slice(&1u32.to_le_bytes()); // interval
    c[28..32].copy_from_slice(&duration_tu.to_le_bytes());
    c[32] = if action == ACTION_REMOVE { 0 } else { 1 }; // repeat
    c[34..36].copy_from_slice(&0x0803u16.to_le_bytes()); // START_NOTIF | END_NOTIF | START_IMMEDIATELY
    c
}

/// `TIME_QUOTA_CMD` (48 bytes v1, 64 bytes v2 low-latency).
pub fn time_quota_cmd(phy: u32, running: bool, low_latency: bool, out: &mut [u8; TIME_QUOTA_LEN_V2]) -> usize {
    out.fill(0);
    let stride = if low_latency { 16 } else { 12 };
    let quota = if running { MAX_QUOTA } else { 0 };
    out[0..4].copy_from_slice(&phy.to_le_bytes());
    out[4..8].copy_from_slice(&quota.to_le_bytes());
    for i in 1..4 {
        let at = i * stride;
        out[at..at + 4].copy_from_slice(&FW_CTXT_INVALID.to_le_bytes());
    }
    4 * stride
}

/// `ADD_STA` (44 bytes v7) for the client's AP station (`sta_id = 0`).
pub fn add_sta_cmd(
    modify: bool,
    bssid: [u8; 6],
    tfd_queue_msk: u32,
    station_flags: u32,
    station_flags_msk: u32,
    assoc_id: u16,
) -> [u8; ADD_STA_V7_LEN] {
    let mut c = [0u8; ADD_STA_V7_LEN];
    c[0] = if modify { 1 } else { 0 };
    c[2..4].copy_from_slice(&0xFFFFu16.to_le_bytes()); // tid_disable_tx (non-agg)
    if !modify {
        c[8..14].copy_from_slice(&bssid);
    }
    c[16] = STATION_ID;
    if modify {
        c[17] = 0x80 | 0x02; // MODIFY_QUEUES | MODIFY_TID_DISABLE_TX
    }
    c[20..24].copy_from_slice(&station_flags.to_le_bytes());
    c[24..28].copy_from_slice(&station_flags_msk.to_le_bytes());
    c[36..38].copy_from_slice(&(assoc_id & 0x3FFF).to_le_bytes());
    c[40..44].copy_from_slice(&tfd_queue_msk.to_le_bytes());
    c
}

/// `REMOVE_STA` (4 bytes).
pub fn rm_sta_cmd(sta_id: u8) -> [u8; 4] {
    [sta_id, 0, 0, 0]
}

/// `SCD_QUEUE_CFG` (12 bytes) with explicit enable/disable and starting `ssn`.
pub fn scd_queue_cfg_ssn(sta: u8, qid: u8, fifo: u8, tid: u8, enable: bool, ssn: u16) -> [u8; 12] {
    let s = ssn.to_le_bytes();
    [0, sta, tid, qid, if enable { 1 } else { 0 }, 0, fifo, 64, s[0], s[1], 0, 0]
}

/// `LQ_CMD` (88 bytes) legacy 802.11a/b/g retry table (`struct iwm_lq_cmd`, OpenBSD `if_iwm.c`).
pub fn lq_cmd(sta_id: u8, channel: u8, tx_ant: u8) -> [u8; LQ_CMD_LEN] {
    let mut c = [0u8; LQ_CMD_LEN];
    let ant = (0..3).find(|i| tx_ant & (1 << i) != 0).unwrap_or(0);
    let siso_ant = 1u8 << ant;
    let dual_ant = if tx_ant & 0x3 == 0x3 { 0x3 } else { siso_ant };
    c[0] = sta_id;
    c[6] = siso_ant; // single_stream_ant_msk: single antenna bit (IWM_ANT_A/B/C)
    c[7] = dual_ant; // dual_stream_ant_msk: IWM_ANT_AB on 2x2, else siso_ant (never 0)
    c[12..14].copy_from_slice(&4000u16.to_le_bytes());
    c[14] = 3;
    c[15] = 0x3F;
    let ant_msk = (siso_ant as u32) << 14;
    let table: &[u32] = if channel >= 36 {
        &[3, 1, 11, 9, 7, 5, 15, 13]
    } else {
        &[3, 1, 11, 9, 7, 5, 15, 13, 0x26E, 0x237, 0x214, 0x20A]
    };
    let fallback = if channel >= 36 { 13 } else { 0x20A };
    for i in 0..16 {
        let rate = (*table.get(i).unwrap_or(&fallback)) | ant_msk;
        let at = 20 + i * 4;
        c[at..at + 4].copy_from_slice(&rate.to_le_bytes());
    }
    c
}

/// `MCAST_FILTER_CMD` (12 bytes).
pub fn mcast_filter_cmd(bssid: [u8; 6], pass_all: bool) -> [u8; MCAST_FILTER_LEN] {
    let mut c = [0u8; MCAST_FILTER_LEN];
    c[0] = 1; // filter_own
    c[3] = if pass_all { 1 } else { 0 };
    c[4..10].copy_from_slice(&bssid);
    c
}

/// `MAC_PM_POWER_TABLE` (40 bytes, CAM / awake with mandatory 25 s keep-alive NDP period).
pub fn mac_power_cmd(id_and_color: u32) -> [u8; MAC_POWER_LEN] {
    let mut c = [0u8; MAC_POWER_LEN];
    c[0..4].copy_from_slice(&id_and_color.to_le_bytes());
    c[6..8].copy_from_slice(&25u16.to_le_bytes()); // keep_alive_seconds >= 25
    c
}

/// `TXPATH_FLUSH` (8 bytes).
pub fn tx_path_flush_cmd(sta_id: u32, tid_mask: u16) -> [u8; TX_PATH_FLUSH_LEN] {
    let mut c = [0u8; TX_PATH_FLUSH_LEN];
    c[0..4].copy_from_slice(&sta_id.to_le_bytes());
    c[4..6].copy_from_slice(&tid_mask.to_le_bytes());
    c
}

/// `REPLY_SF_CFG_CMD` (92 bytes, `state = 1` FULL_ON) with OpenBSD watermarks and aging timers.
pub fn sf_cfg_cmd(state: u32) -> [u8; SF_CFG_LEN] {
    let mut c = [0u8; SF_CFG_LEN];
    c[0..4].copy_from_slice(&state.to_le_bytes());
    c[4..8].copy_from_slice(&4096u32.to_le_bytes()); // IWM_SF_W_MARK_SCAN
    c[8..12].copy_from_slice(&4096u32.to_le_bytes()); // IWM_SF_W_MARK_SISO / LEGACY
    for i in 0..10 {
        let at = 12 + i * 4;
        c[at..at + 4].copy_from_slice(&1_000_000u32.to_le_bytes());
    }
    for s in 0..5 {
        let (aging, idle): (u32, u32) = if state == 1 {
            if s == 2 { (10016, 2016) } else { (2016, 320) }
        } else {
            (400, 160)
        };
        let at = 52 + s * 8;
        c[at..at + 4].copy_from_slice(&aging.to_le_bytes());
        c[at + 4..at + 8].copy_from_slice(&idle.to_le_bytes());
    }
    c
}

/// Inputs for `tx_cmd` (`IWM_TX_CMD`, 56 bytes).
#[derive(Clone, Copy)]
pub struct TxCmdParams {
    pub frame_len: u16,
    pub hdr_len: u8,
    pub is_mgmt: bool,
    pub unicast: bool,
    pub channel: u8,
    pub tx_ant: u8,
    pub dram_pa: u64,
}

/// `IWM_TX_CMD` (56 bytes, `sec_ctl = 0` for software CCMP).
pub fn tx_cmd(p: &TxCmdParams) -> [u8; TX_CMD_LEN] {
    let mut c = [0u8; TX_CMD_LEN];
    c[0..2].copy_from_slice(&p.frame_len.to_le_bytes());
    let offload: u16 = if p.hdr_len & 3 != 0 { 0x2000 } else { 0 }; // OFFLD_PAD
    c[2..4].copy_from_slice(&offload.to_le_bytes());
    let mut flags: u32 = 0x1000 | 0x2000; // BT_DIS | SEQ_CTL
    if p.unicast {
        flags |= 0x8; // ACK
    }
    if p.hdr_len & 3 != 0 {
        flags |= 0x10_0000; // MH_PAD
    }
    if !p.is_mgmt && p.unicast {
        flags |= 0x10; // STA_RATE
    }
    c[4..8].copy_from_slice(&flags.to_le_bytes());
    let ant = (0..3).find(|i| p.tx_ant & (1 << i) != 0).unwrap_or(0);
    let base_rate = if p.channel >= 36 { 13u32 } else { 10u32 | 0x200 };
    let rate = base_rate | ((1u32 << ant) << 14);
    c[12..16].copy_from_slice(&rate.to_le_bytes());
    c[16] = STATION_ID;
    c[17] = 0; // IWM_TX_CMD_SEC_NONE (software CCMP)
    c[40..44].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // LIFE_TIME_INFINITE
    c[44..48].copy_from_slice(&(p.dram_pa as u32).to_le_bytes());
    c[48] = (p.dram_pa >> 32) as u8;
    c[49] = 60; // rts_retry_limit
    c[50] = if p.is_mgmt { 15 } else { 64 }; // data_retry_limit
    c[51] = if p.is_mgmt { MAX_TID_COUNT } else { TID_NON_QOS };
    c[52..54].copy_from_slice(&(if p.is_mgmt { 2u16 } else { 0u16 }).to_le_bytes());
    c
}

/// Scheduler byte-count entry for a TX frame on `sta_id`, scaling by 4 when `dw_bc_table` is set.
pub fn tx_byte_count(frame_len: usize, sta_id: u8, dw_bc_table: bool) -> u16 {
    let mut bc = frame_len + 8;
    if dw_bc_table {
        bc = bc.div_ceil(4);
    }
    ((sta_id as u16) << 12) | ((bc as u16) & 0x0FFF)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AUX: u8 = 3; // a test value; the driver passes the reference's AUX_STA_ID

    fn setup(channels: &[u8]) -> ScanSetup<'_> {
        ScanSetup { channels, n_scan_channels: 40, tx_ant: 0b11, rx_ant: 0b11, band_5ghz: true, aux_sta: AUX }
    }

    #[test]
    fn the_command_queue_follows_dqa() {
        assert_eq!((command_queue(true), aux_queue(true)), (0, 1), "DQA firmware: both 7265 files");
        assert_eq!((command_queue(false), aux_queue(false)), (9, 15), "older firmware");
    }

    #[test]
    fn a_wide_command_has_the_eight_byte_header() {
        let mut out = [0u8; 16];
        let n = command_wide(DQA_ENABLE.0, DQA_ENABLE.1, 7, 0, &dqa_enable(0), &mut out).unwrap();
        assert_eq!(&out[..n], &[0x00, 0x05, 7, 0, 4, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(command_wide(4, 4, 0, 0, &[0; 9], &mut out), None, "too long for the buffer");
    }

    #[test]
    fn phy_db_section_is_type_length_bytes() {
        let mut out = [0u8; 8];
        let n = phy_db(PHY_DB_CALIB_CHG_TXP, &[9, 8, 7], &mut out).unwrap();
        assert_eq!(&out[..n], &[5, 0, 3, 0, 9, 8, 7]);
        assert_eq!(phy_db(1, &[0; 5], &mut out), None);
    }

    #[test]
    fn the_aux_station_and_its_queue() {
        let c = add_aux_sta(AUX, 1);
        assert_eq!(&c[2..8], &[0xFF, 0xFF, 4, 0, 0, 0]);
        assert_eq!(c[16], AUX);
        assert_eq!(&c[40..44], &[2, 0, 0, 0]);
        assert!(add_sta_ok(&[1, 0, 0, 0]) && !add_sta_ok(&[2, 0, 0, 0]) && !add_sta_ok(&[1]));
        assert_eq!(scd_queue_cfg(AUX, 1, TX_FIFO_MCAST, MAX_TID_COUNT), [0, AUX, 8, 1, 1, 0, 5, 64, 0, 0, 0, 0]);
    }

    #[test]
    fn mcc_world_and_its_reply() {
        let c = mcc_update(true);
        assert_eq!(&c[..3], &[b'Z', b'Z', 0x10]);
        assert_eq!(mcc_update(false)[2], 0);
        let mut r = vec![0u8; 16 + 8];
        r[12] = 2;
        assert_eq!(mcc_reply_v3(&r), Some(2));
        r.push(0);
        assert_eq!(mcc_reply_v3(&r), None, "a length that does not match the channel count");
        assert_eq!(mcc_reply_v3(&[0; 15]), None);
    }

    /// Both firmware files' settings (40 scan channels; the 2.4 GHz channels, then the 5 GHz ones the NVM allows).
    #[test]
    fn the_scan_request_is_passive_for_both_firmware_files() {
        let all: Vec<u8> = crate_channels();
        for (name, chans) in [("7265D-29", &all[..]), ("7265-17, 2.4 GHz only", &all[..14])] {
            let mut out = vec![0u8; lmac_scan_len(40)];
            let n = lmac_scan(&setup(chans), &mut out).unwrap();
            assert_eq!(n, 764 + 480 + 528, "{}", name);
            assert!(lmac_scan_is_passive(&out, 40), "{}: not passive", name);
            assert_eq!(out[4] as usize, chans.len());
            assert_eq!(out[6], 110, "passive dwell");
            for (i, &ch) in chans.iter().enumerate() {
                let at = LMAC_FIXED + LMAC_CHANNEL * i;
                assert_eq!(u16::from_le_bytes([out[at + 4], out[at + 5]]), ch as u16);
            }
        }
    }

    #[test]
    fn the_passive_check_refuses_each_active_sign() {
        let all = crate_channels();
        let mut base = vec![0u8; lmac_scan_len(40)];
        lmac_scan(&setup(&all), &mut base).unwrap();
        let flip = |f: &dyn Fn(&mut Vec<u8>)| {
            let mut r = base.clone();
            f(&mut r);
            lmac_scan_is_passive(&r, 40)
        };
        assert!(!flip(&|r| r[12] &= !2), "PASSIVE cleared");
        assert!(!flip(&|r| r[12] |= 4), "PRE_CONNECTION set");
        assert!(!flip(&|r| { r[56] = 0; r[57] = 4; r[58] = b'h'; }), "a directed SSID");
        assert!(!flip(&|r| r[LMAC_FIXED + LMAC_CHANNEL * 5] |= 2), "one channel naming SSID 0");
        assert!(!flip(&|r| { let p = LMAC_FIXED + LMAC_CHANNEL * 40; r[p + 2] = 24; }), "a probe template segment");
        assert!(!flip(&|r| { let n = r.len(); r[n - 1] = 0x40; }), "a byte in the probe buffer");
        assert!(!flip(&|r| r.truncate(100)), "the wrong length");
    }

    #[test]
    fn the_scan_request_refuses_too_many_or_no_channels() {
        let mut out = vec![0u8; lmac_scan_len(40)];
        let many = [1u8; 41];
        assert_eq!(lmac_scan(&setup(&many), &mut out), None);
        assert_eq!(lmac_scan(&setup(&[]), &mut out), None);
        let mut short = vec![0u8; 100];
        assert_eq!(lmac_scan(&setup(&[1]), &mut short), None);
    }

    #[test]
    fn a_phy_context_on_channel_1() {
        let c = phy_context_add(2, 1, 0b11, 0b01);
        assert_eq!(&c[0..8], &[2, 0, 0, 0, 1, 0, 0, 0], "id 2, action add");
        assert_eq!(&c[16..20], &channel_info_v1(1, BAND_24, WIDTH_20, CTRL_POS_1_BELOW));
        assert_eq!(u32::from_le_bytes([c[20], c[21], c[22], c[23]]), 1);
        assert_eq!(u32::from_le_bytes([c[24], c[25], c[26], c[27]]), (0b11 << 1) | (1 << 10) | (1 << 12));
    }

    #[test]
    fn descriptors_go_only_to_the_command_queue() {
        let mut ring = vec![0u8; 256 * TFD_LEN];
        let tfd = [0x5Au8; TFD_LEN];
        for dqa in [true, false] {
            let (cmd, aux) = (command_queue(dqa), aux_queue(dqa));
            assert!(!write_tfd(&mut ring, aux, cmd, 0, &tfd), "a descriptor written to the scan station's queue");
            for other in 0..31 {
                if other != cmd {
                    assert!(!write_tfd(&mut ring, other, cmd, 3, &tfd), "a descriptor written to queue {}", other);
                }
            }
            assert_eq!(queued_tfds(&ring), 0, "a refused write still changed the ring");
            assert!(write_tfd(&mut ring, cmd, cmd, 255, &tfd));
            assert!(!write_tfd(&mut ring, cmd, cmd, 256, &tfd), "past the ring's end");
            assert_eq!(queued_tfds(&ring), 1);
            ring.fill(0);
        }
    }

    fn crate_channels() -> Vec<u8> {
        vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 36, 40, 44, 48, 52, 56, 60, 64, 100, 104, 108, 112, 116, 120,
            124, 128, 132, 136, 140, 144, 149, 153, 157, 161, 165]
    }

    #[test]
    fn w7_context_and_tx_builders_match_reference() {
        let mac = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
        let bssid = [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF];
        let m = mac_ctx_cmd(ACTION_ADD, mac, bssid, 6, 100, false, 0, true, true);
        assert_eq!(m.len(), MAC_CTX_LEN);
        assert_eq!(u32::from_le_bytes(m[4..8].try_into().unwrap()), ACTION_ADD);
        assert_eq!(u32::from_le_bytes(m[8..12].try_into().unwrap()), 5);
        assert_eq!(&m[16..22], &mac);
        assert_eq!(&m[24..30], &bssid);
        assert_eq!(u32::from_le_bytes(m[52..56].try_into().unwrap()), 0x44);
        assert_eq!(u32::from_le_bytes(m[100..104].try_into().unwrap()), 0);
        assert_eq!(u32::from_le_bytes(m[116..120].try_into().unwrap()), 0);
        let ma = mac_ctx_cmd_timed(
            ACTION_MODIFY,
            mac,
            bssid,
            6,
            100,
            true,
            7,
            true,
            true,
            Some(AssocTiming { dtim_period: 2, dtim_count: 1, sys_time: 10_000, beacon_tsf: 200_000 }),
        );
        assert_eq!(u32::from_le_bytes(ma[100..104].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(ma[104..108].try_into().unwrap()), 10_000 + 102_400);
        assert_eq!(u64::from_le_bytes(ma[108..116].try_into().unwrap()), 200_000 + 102_400);
        assert_eq!(u32::from_le_bytes(ma[116..120].try_into().unwrap()), 100);
        assert_eq!(u32::from_le_bytes(ma[120..124].try_into().unwrap()), iwm_reciprocal(100));
        assert_eq!(u32::from_le_bytes(ma[124..128].try_into().unwrap()), 200);
        assert_eq!(u32::from_le_bytes(ma[128..132].try_into().unwrap()), iwm_reciprocal(200));
        assert_eq!(u32::from_le_bytes(ma[136..140].try_into().unwrap()), 7);
        assert_eq!(u32::from_le_bytes(ma[140..144].try_into().unwrap()), 10_000);

        let mut b = [0u8; BINDING_LEN_CDB];
        assert_eq!(binding_cmd(ACTION_ADD, 0, 0, false, &mut b), 24);
        assert_eq!(u32::from_le_bytes(b[12..16].try_into().unwrap()), FW_CTXT_INVALID);
        assert_eq!(binding_cmd(ACTION_ADD, 0, 0, true, &mut b), 28);

        let te = time_event_cmd(ACTION_ADD, 0, 200, 50, 0);
        assert_eq!(te.len(), 36);
        assert_eq!(u16::from_le_bytes(te[34..36].try_into().unwrap()), 0x0803);

        let mut tq = [0u8; TIME_QUOTA_LEN_V2];
        assert_eq!(time_quota_cmd(0, true, false, &mut tq), 48);
        assert_eq!(u32::from_le_bytes(tq[4..8].try_into().unwrap()), MAX_QUOTA);
        assert_eq!(u32::from_le_bytes(tq[12..16].try_into().unwrap()), FW_CTXT_INVALID);
        assert_eq!(time_quota_cmd(0, false, true, &mut tq), 64);
        assert_eq!(u32::from_le_bytes(tq[16..20].try_into().unwrap()), FW_CTXT_INVALID);

        let sta = add_sta_cmd(false, bssid, 1 << DQA_MIN_MGMT_QUEUE, 0, 0, 0);
        assert_eq!((sta.len(), sta[16]), (44, STATION_ID));
        assert_eq!(u32::from_le_bytes(sta[40..44].try_into().unwrap()), 1 << 5);
        assert_eq!(rm_sta_cmd(STATION_ID), [0, 0, 0, 0]);
        assert_eq!(scd_queue_cfg_ssn(0, 5, TX_FIFO_BE, MAX_TID_COUNT, true, 0), [0, 0, 8, 5, 1, 0, 1, 64, 0, 0, 0, 0]);
        let lq5 = lq_cmd(0, 149, 0x3);
        assert_eq!(lq5.len(), 88);
        assert_eq!((lq5[6], lq5[7]), (0x1, 0x3));
        assert_eq!(u32::from_le_bytes(lq5[20..24].try_into().unwrap()), 3 | (1 << 14));
        assert_eq!(u32::from_le_bytes(lq5[80..84].try_into().unwrap()), 13 | (1 << 14));
        let lq24 = lq_cmd(0, 11, 0x3);
        assert_eq!((lq24[6], lq24[7]), (0x1, 0x3));
        assert_eq!(u32::from_le_bytes(lq24[80..84].try_into().unwrap()), 0x20A | (1 << 14));
        assert_eq!(mcast_filter_cmd(bssid, true).len(), 12);
        let pm = mac_power_cmd(0);
        assert_eq!(pm.len(), 40);
        assert_eq!(u16::from_le_bytes(pm[6..8].try_into().unwrap()), 25);
        assert_eq!(tx_path_flush_cmd(0, 0xFFFF).len(), 8);
        let sf = sf_cfg_cmd(1);
        assert_eq!(sf.len(), 92);
        assert_eq!(u32::from_le_bytes(sf[4..8].try_into().unwrap()), 4096);

        let tc = tx_cmd(&TxCmdParams {
            frame_len: 48,
            hdr_len: 24,
            is_mgmt: false,
            unicast: true,
            channel: 6,
            tx_ant: 1,
            dram_pa: 0x1_2345_6000,
        });
        assert_eq!(tc.len(), 56);
        assert_eq!(tc[17], 0, "software CCMP leaves sec_ctl at zero");
        assert_eq!(tc[51], TID_NON_QOS);
        assert_eq!(tx_byte_count(48, 0, true), 14);
        assert_eq!(tx_byte_count(48, 0, false), 56);

        let mut ring = vec![0u8; 256 * TFD_LEN];
        let tfd = [0x33u8; TFD_LEN];
        assert!(write_tfd_tx(&mut ring, 5, 5, 0, &tfd));
        assert!(!write_tfd_tx(&mut ring, 1, 5, 1, &tfd));
        assert!(!write_tfd_tx(&mut ring, 15, 15, 1, &tfd));
    }

    #[test]
    fn power_table_keeps_card_awake_cam() {
        assert_eq!(power_table(), [0, 0, 0, 0]);
    }

    #[test]
    fn scan_heal_gate_thresholds_and_rate_limit() {
        let mut gate = ScanHealGate::new();
        assert!(!gate.should_heal(false, false, 0, 10_000), "unfinished scan must not heal");
        assert!(!gate.should_heal(true, true, 0, 10_000), "connected station must not heal");
        assert!(!gate.should_heal(true, false, SCAN_HEAL_MIN_FRAMES, 10_000), "20 frames is healthy");
        assert_eq!(gate.count, 0);

        assert!(gate.should_heal(true, false, 1, 5_000), "first deaf scan heals even under 60 s uptime");
        assert_eq!((gate.count, gate.last_frames, gate.last_heal_ms), (1, 1, Some(5_000)));

        assert!(!gate.should_heal(true, false, 0, 5_000 + SCAN_HEAL_COOLDOWN_MS - 1), "rate-limited before 60 s");
        assert_eq!(gate.count, 1);

        assert!(gate.should_heal(true, false, 19, 5_000 + SCAN_HEAL_COOLDOWN_MS), "allowed once 60 s elapsed");
        assert_eq!((gate.count, gate.last_frames, gate.last_heal_ms), (2, 19, Some(65_000)));
    }
}
