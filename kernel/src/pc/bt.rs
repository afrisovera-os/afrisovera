//! Bluetooth slice 1 + slice 1a (UNIVERSAL_CLASS_DRIVERS_PLAN.md): HCI transport over USB,
//! Intel legacy controller startup/patching, passive/active scan, initiator-only BLE LE Connect,
//! L2CAP ACL framing (`bt_l2cap.rs`), ATT/GATT HOGP mouse discovery (`bt_gatt.rs`), and relative
//! pointer/wheel dispatch (`hidparse.rs`, `ps2::accelerate`, `xhci::pointer_input`, `uart::console_wheel`).
//! Read-only towards peers until the user explicitly types `bt connect <index|masked-prefix>`.
//! Privacy: peer and own BD_ADDR are always masked via `btparse::masked`; remote names stay on
//! screen only unless `opt/afrisovera/bt-names-serial` is set. Zero dynamic `asili::register`.

use core::ptr::{addr_of, addr_of_mut};
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};

use crate::bt_gatt::{self, HogpClient, HogpMap};
use crate::bt_l2cap::{self, Reasm};
use crate::btparse::{self, Asm, Event, Rec, Table};

static mut ASM: Asm = Asm::new();
static mut TABLE: Table = Table::new();
static mut REASM: Reasm = Reasm::new();
static mut HOGP_MAP: HogpMap = HogpMap::EMPTY;
static mut BT_REM: (i32, i32) = (0, 0);
static mut BT_LAST_NS: u64 = 0;

/// Channel 1: HCI command/event reply.
static WAIT_OP: AtomicU16 = AtomicU16::new(0);
static mut REPLY: ([u8; btparse::EVENT_MAX], usize) = ([0; btparse::EVENT_MAX], 0);
static REPLIED: AtomicBool = AtomicBool::new(false);

/// Disconnected sentinel (BT Core Spec Vol 4 Part E 5.4.2 reserves 0x0000..=0x0EFF for active handles).
const NO_HANDLE: u16 = 0xFFFF;
const ATT_SRV_CAP: usize = 8;

/// Channel 2: HCI LE connection / disconnection state.
static CONN_WAIT: AtomicBool = AtomicBool::new(false);
static CONN_DONE: AtomicBool = AtomicBool::new(false);
static mut CONN_RES: (u8, u16, u8, [u8; 6]) = (0, 0, 0, [0; 6]);
static CONN_HANDLE: AtomicU16 = AtomicU16::new(NO_HANDLE);
static mut CONN_PEER_MASKED: [u8; 17] = *b"--:--:--:--:--:--";
static DISCONN_DONE: AtomicBool = AtomicBool::new(false);
static ACL_CREDITS: AtomicU16 = AtomicU16::new(0);
static ACL_MAX_CREDITS: AtomicU16 = AtomicU16::new(0);

/// Channel 3: ATT request/response and pending L2CAP/ATT control replies (sent in mainline/service).
static ATT_WAIT: AtomicBool = AtomicBool::new(false);
static ATT_REPLIED: AtomicBool = AtomicBool::new(false);
static mut ATT_REPLY: ([u8; bt_l2cap::MAX_SDU], usize) = ([0; bt_l2cap::MAX_SDU], 0);
static HOGP_ACTIVE: AtomicBool = AtomicBool::new(false);
static IN_SERVICE: AtomicBool = AtomicBool::new(false);
static SIG_PENDING: AtomicBool = AtomicBool::new(false);
static mut SIG_BUF: ([u8; 16], usize) = ([0; 16], 0);
static SMP_REJECT_PENDING: AtomicBool = AtomicBool::new(false);
static mut ATT_SRV_Q: [([u8; 8], u8); ATT_SRV_CAP] = [([0; 8], 0); ATT_SRV_CAP];
static ATT_SRV_HEAD: AtomicU16 = AtomicU16::new(0);
static ATT_SRV_TAIL: AtomicU16 = AtomicU16::new(0);

static SCANNING: AtomicBool = AtomicBool::new(false);
static EVENTS: AtomicU64 = AtomicU64::new(0);
static BAD: AtomicU64 = AtomicU64::new(0);
static STRAY: AtomicU64 = AtomicU64::new(0);
static ACL_TX_PKTS: AtomicU64 = AtomicU64::new(0);
static ACL_RX_PKTS: AtomicU64 = AtomicU64::new(0);
static ATT_STRAY: AtomicU64 = AtomicU64::new(0);
static HOGP_REPORTS: AtomicU64 = AtomicU64::new(0);
static HOGP_WHEEL: AtomicU64 = AtomicU64::new(0);

/// What `bt` found when it started the controller.
#[derive(Clone, Copy)]
struct Info {
    started: bool,
    hci: (u8, u16),
    lmp: (u8, u16),
    maker: u16,
    addr: [u8; 6],
    acl: (u16, u16),
    /// Intel Read Version (hw platform, variant, revision, fw variant, revision, build num, ww, yy, patch num)
    intel: Option<[u8; 9]>,
    /// The firmware line: "ROM ...", or the patch applied.
    fw: &'static str,
    patched: Option<&'static str>,
}
static mut INFO: Info = Info {
    started: false,
    hci: (0, 0),
    lmp: (0, 0),
    maker: 0,
    addr: [0; 6],
    acl: (0, 0),
    intel: None,
    fw: "not started (type `bt`)",
    patched: None,
};

/// The AfriSovera test controller (scripts/ci/qemu-hci-test.patch), which plays an Intel legacy chip.
const TEST_ID: (u16, u16) = (0x46F4, 0xAF02);
/// Intel's legacy controllers (before the bootloader parts).
const INTEL_LEGACY: [u16; 4] = [0x07DC, 0x0A2A, 0x0A2B, 0x0AA7];
/// Intel Generation-2 TLV controllers (9260, AX200, AX201, AX210, AX211, BE200, 9560), which use TLV probes instead of legacy `.bseq` patches (`W17-C` / `W19-A2`).
const INTEL_GEN2_TLV: [u16; 7] = [0x0025, 0x0026, 0x0029, 0x0032, 0x0033, 0x0036, 0x0AAA];

/// One event packet from the interrupt endpoint (xhci.rs, timer interrupt).
pub fn packet(pkt: &[u8]) {
    // SAFETY: only the timer interrupt runs this (one core); mainline reads REPLY/CONN_RES only after
    // REPLIED/CONN_DONE (Acquire) and TABLE only while SCANNING is off.
    unsafe {
        let asm = &mut *addr_of_mut!(ASM);
        let before = asm.dropped;
        asm.packet(pkt, &mut |e| {
            EVENTS.fetch_add(1, Ordering::Relaxed);
            match btparse::event(e) {
                Err(_) => {
                    BAD.fetch_add(1, Ordering::Relaxed);
                }
                Ok(ev) => match ev {
                    Event::Complete { opcode, .. } | Event::Status { opcode, .. } => {
                        let want = WAIT_OP.load(Ordering::Relaxed);
                        if want != 0 && opcode == want && !REPLIED.load(Ordering::Relaxed) {
                            let r = &mut *addr_of_mut!(REPLY);
                            r.0[..e.len()].copy_from_slice(e);
                            r.1 = e.len();
                            REPLIED.store(true, Ordering::Release);
                        } else {
                            STRAY.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    Event::LeConn { status, handle, peer_kind, peer, .. } => {
                        if CONN_WAIT.load(Ordering::Acquire) && !CONN_DONE.load(Ordering::Relaxed) {
                            if status == 0 && handle <= 0x0EFF {
                                (*addr_of_mut!(REASM)).set_handle(handle);
                                let max_c = ACL_MAX_CREDITS.load(Ordering::Acquire);
                                ACL_CREDITS.store(max_c, Ordering::Release);
                                CONN_HANDLE.store(handle, Ordering::Release);
                            }
                            *addr_of_mut!(CONN_RES) = (status, handle, peer_kind, peer);
                            CONN_DONE.store(true, Ordering::Release);
                        }
                    }
                    Event::Disconnect { status, handle, .. } => {
                        let active = CONN_HANDLE.load(Ordering::Acquire);
                        if status == 0 && active != NO_HANDLE && handle == active {
                            HOGP_ACTIVE.store(false, Ordering::Release);
                            CONN_HANDLE.store(NO_HANDLE, Ordering::Release);
                            ACL_CREDITS.store(0, Ordering::Release);
                            (*addr_of_mut!(REASM)).reset();
                            DISCONN_DONE.store(true, Ordering::Release);
                        }
                    }
                    Event::NumCompleted { n, body } => {
                        let active = CONN_HANDLE.load(Ordering::Acquire);
                        let max_c = ACL_MAX_CREDITS.load(Ordering::Acquire);
                        btparse::completed_pairs(n, body, |handle, count| {
                            if active != NO_HANDLE && handle == active && count > 0 {
                                let _ = ACL_CREDITS.fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                                    Some(cur.saturating_add(count).min(max_c))
                                });
                            }
                        });
                    }
                    _ => {
                        if SCANNING.load(Ordering::Relaxed) {
                            (*addr_of_mut!(TABLE)).take(&ev);
                        }
                    }
                },
            }
        });
        BAD.fetch_add(asm.dropped - before, Ordering::Relaxed);
    }
}

/// Enqueue a short ATT server/confirmation PDU from IRQ context for mainline `service()`.
unsafe fn queue_att_srv_reply(pdu: &[u8]) {
    if pdu.is_empty() || pdu.len() > 8 {
        return;
    }
    let head = ATT_SRV_HEAD.load(Ordering::Acquire);
    let tail = ATT_SRV_TAIL.load(Ordering::Relaxed);
    if tail.wrapping_sub(head) >= ATT_SRV_CAP as u16 {
        ATT_STRAY.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let idx = (tail as usize) & (ATT_SRV_CAP - 1);
    let slot = &mut (*addr_of_mut!(ATT_SRV_Q))[idx];
    slot.0[..pdu.len()].copy_from_slice(pdu);
    slot.1 = pdu.len() as u8;
    ATT_SRV_TAIL.store(tail.wrapping_add(1), Ordering::Release);
}

/// One HCI ACL packet from the bulk-IN endpoint (xhci.rs, timer interrupt).
pub fn acl_packet(pkt: &[u8]) {
    ACL_RX_PKTS.fetch_add(1, Ordering::Relaxed);
    // SAFETY: timer interrupt only; HOGP_MAP is written before HOGP_ACTIVE is published (Release/Acquire).
    unsafe {
        if CONN_HANDLE.load(Ordering::Acquire) == NO_HANDLE {
            return;
        }
        let reasm = &mut *addr_of_mut!(REASM);
        reasm.feed(pkt, &mut |cid, sdu| match cid {
            bt_l2cap::CID_ATT => {
                let Some(&op) = sdu.first() else {
                    ATT_STRAY.fetch_add(1, Ordering::Relaxed);
                    return;
                };
                if op == bt_gatt::ATT_HANDLE_VALUE_NTF {
                    if let Ok(bt_gatt::AttPdu::Notification { handle, value }) = bt_gatt::parse_att(sdu) {
                        if HOGP_ACTIVE.load(Ordering::Acquire) {
                            let map = &*addr_of!(HOGP_MAP);
                            if let Some(delta) = bt_gatt::decode_notification(map, handle, value) {
                                HOGP_REPORTS.fetch_add(1, Ordering::Relaxed);
                                if delta.wheel != 0 {
                                    HOGP_WHEEL.fetch_add(delta.wheel.unsigned_abs() as u64, Ordering::Relaxed);
                                    crate::uart::console_wheel(-delta.wheel);
                                }
                                let now = crate::timer::cycles();
                                let hz = crate::timer::hz().max(1000);
                                let ms = (now.wrapping_sub(BT_LAST_NS) / (hz / 1000).max(1)).clamp(1, 100) as u32;
                                BT_LAST_NS = now;
                                if ms == 100 {
                                    BT_REM = (0, 0);
                                }
                                let (ax, ay, _) = crate::ps2::accelerate(delta.dx, delta.dy, ms, 16, &mut *addr_of_mut!(BT_REM));
                                crate::xhci::pointer_input(delta.buttons, ax, ay);
                            }
                        }
                    }
                } else if bt_gatt::is_att_response(op) {
                    if ATT_WAIT.load(Ordering::Acquire) && !ATT_REPLIED.load(Ordering::Relaxed) {
                        let n = sdu.len().min(bt_l2cap::MAX_SDU);
                        let r = &mut *addr_of_mut!(ATT_REPLY);
                        r.0[..n].copy_from_slice(&sdu[..n]);
                        r.1 = n;
                        ATT_REPLIED.store(true, Ordering::Release);
                    } else {
                        ATT_STRAY.fetch_add(1, Ordering::Relaxed);
                    }
                } else {
                    let mut rsp = [0u8; 8];
                    if let Some(n) = bt_gatt::peer_att_reply(sdu, &mut rsp) {
                        queue_att_srv_reply(&rsp[..n]);
                    } else {
                        ATT_STRAY.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            bt_l2cap::CID_LE_SIG => {
                let mut rsp = [0u8; 16];
                if let Some(n) = bt_l2cap::handle_le_sig(sdu, &mut rsp) {
                    if !SIG_PENDING.load(Ordering::Acquire) {
                        let slot = &mut *addr_of_mut!(SIG_BUF);
                        slot.0[..n].copy_from_slice(&rsp[..n]);
                        slot.1 = n;
                        SIG_PENDING.store(true, Ordering::Release);
                    }
                }
            }
            bt_l2cap::CID_SMP => {
                if bt_l2cap::handle_smp_slice1a(sdu).is_some() {
                    SMP_REJECT_PENDING.store(true, Ordering::Release);
                }
            }
            _ => {}
        });
    }
}

/// True while an L2CAP LE Signaling, SMP refusal, or peer ATT reply needs to be sent from mainline `service()`.
pub fn has_pending() -> bool {
    SIG_PENDING.load(Ordering::Acquire)
        || SMP_REJECT_PENDING.load(Ordering::Acquire)
        || ATT_SRV_HEAD.load(Ordering::Acquire) != ATT_SRV_TAIL.load(Ordering::Acquire)
}

/// True while an active BLE HOGP mouse is attached and dispatching pointer reports.
pub fn hogp_active() -> bool {
    HOGP_ACTIVE.load(Ordering::Acquire)
}

/// Non-blocking single-packet ACL transmit for `service()`: never waits, never calls `uart::getc()`.
fn try_send_acl_nb(handle: u16, cid: u16, pdu: &[u8]) -> bool {
    // SAFETY: INFO.acl.0 is written at start() before any connection can open.
    let raw_mtu = unsafe { (*addr_of!(INFO)).acl.0 };
    let acl_mtu = (raw_mtu as usize).clamp(27, 1021);
    if 4 + pdu.len() > acl_mtu {
        return false;
    }
    let mut pkt = [0u8; 4 + 4 + 32];
    let Some(n) = bt_l2cap::encode_acl(handle, cid, pdu, &mut pkt) else {
        return false;
    };
    if !crate::xhci::bt_acl_can_send() || !take_acl_credit() {
        return false;
    }
    if !crate::xhci::bt_acl_send(&pkt[..n]) {
        refund_acl_credit();
        return false;
    }
    ACL_TX_PKTS.fetch_add(1, Ordering::Relaxed);
    true
}

fn service_inner() {
    let handle = CONN_HANDLE.load(Ordering::Acquire);
    if handle == NO_HANDLE {
        SIG_PENDING.store(false, Ordering::Release);
        SMP_REJECT_PENDING.store(false, Ordering::Release);
        ATT_SRV_HEAD.store(ATT_SRV_TAIL.load(Ordering::Acquire), Ordering::Release);
        return;
    }
    loop {
        let head = ATT_SRV_HEAD.load(Ordering::Relaxed);
        let tail = ATT_SRV_TAIL.load(Ordering::Acquire);
        if head == tail {
            break;
        }
        let idx = (head as usize) & (ATT_SRV_CAP - 1);
        // SAFETY: only `service_inner()` advances ATT_SRV_HEAD (single consumer under IN_SERVICE).
        let (buf, n) = unsafe { *addr_of!(ATT_SRV_Q[idx]) };
        if !try_send_acl_nb(handle, bt_l2cap::CID_ATT, &buf[..n as usize]) {
            break;
        }
        ATT_SRV_HEAD.store(head.wrapping_add(1), Ordering::Release);
    }
    if SIG_PENDING.load(Ordering::Acquire) {
        // SAFETY: SIG_BUF is immutable while SIG_PENDING is true.
        let (buf, n) = unsafe { *addr_of!(SIG_BUF) };
        if try_send_acl_nb(handle, bt_l2cap::CID_LE_SIG, &buf[..n]) {
            SIG_PENDING.store(false, Ordering::Release);
        }
    }
    if SMP_REJECT_PENDING.swap(false, Ordering::AcqRel) {
        let pdu = [bt_l2cap::SMP_PAIRING_FAILED, bt_l2cap::SMP_REASON_NOT_SUPPORTED];
        if !try_send_acl_nb(handle, bt_l2cap::CID_SMP, &pdu) {
            SMP_REJECT_PENDING.store(true, Ordering::Release);
        }
    }
}

/// Flush pending L2CAP Signaling / SMP rejections / peer ATT replies in mainline context (non-blocking, non-reentrant).
pub fn service() {
    if IN_SERVICE.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        return;
    }
    service_inner();
    IN_SERVICE.store(false, Ordering::Release);
}

/// The controller went (unplugged): everything forgotten.
pub fn gone() {
    SCANNING.store(false, Ordering::Relaxed);
    WAIT_OP.store(0, Ordering::Relaxed);
    CONN_WAIT.store(false, Ordering::Release);
    CONN_DONE.store(false, Ordering::Release);
    ATT_WAIT.store(false, Ordering::Release);
    ATT_REPLIED.store(false, Ordering::Release);
    HOGP_ACTIVE.store(false, Ordering::Release);
    CONN_HANDLE.store(NO_HANDLE, Ordering::Release);
    ACL_CREDITS.store(0, Ordering::Release);
    ACL_MAX_CREDITS.store(0, Ordering::Release);
    SIG_PENDING.store(false, Ordering::Release);
    SMP_REJECT_PENDING.store(false, Ordering::Release);
    ATT_SRV_HEAD.store(0, Ordering::Release);
    ATT_SRV_TAIL.store(0, Ordering::Release);
    DISCONN_DONE.store(true, Ordering::Release);
    // SAFETY: the controller is gone (and xhci::service holds BUSY = true), so no event or ACL packet arrives meanwhile.
    unsafe {
        (*addr_of_mut!(ASM)).reset();
        (*addr_of_mut!(TABLE)).clear();
        (*addr_of_mut!(REASM)).reset();
        HOGP_MAP = HogpMap::EMPTY;
        BT_REM = (0, 0);
        INFO.started = false;
        INFO.acl = (0, 0);
        INFO.fw = "not started (type `bt`)";
        INFO.patched = None;
    }
}

/// Send one command and wait for its Command Complete or Command Status (2 s): the whole answer event.
fn cmd(opcode: u16, params: &[u8], out: &mut [u8; btparse::EVENT_MAX]) -> Result<usize, &'static str> {
    if params.len() > 255 {
        return Err("a command too long");
    }
    let mut pkt = [0u8; 258];
    pkt[..2].copy_from_slice(&opcode.to_le_bytes());
    pkt[2] = params.len() as u8;
    pkt[3..3 + params.len()].copy_from_slice(params);
    REPLIED.store(false, Ordering::Relaxed);
    WAIT_OP.store(opcode, Ordering::Release);
    if !crate::xhci::bt_command(&pkt[..3 + params.len()]) {
        WAIT_OP.store(0, Ordering::Relaxed);
        return Err("the controller refused the command on the USB control pipe");
    }
    let t0 = crate::sched::ticks();
    while !REPLIED.load(Ordering::Acquire) {
        if crate::sched::ticks().wrapping_sub(t0) > 200 {
            WAIT_OP.store(0, Ordering::Relaxed);
            return Err("no answer in 2 s");
        }
        crate::cpu::wfi();
    }
    WAIT_OP.store(0, Ordering::Relaxed);
    // SAFETY: REPLIED (Acquire) says the interrupt has finished writing REPLY and will not write it again until
    // the next command clears REPLIED.
    let r = unsafe { &*addr_of!(REPLY) };
    out[..r.1].copy_from_slice(&r.0[..r.1]);
    Ok(r.1)
}

/// `cmd` for a command answered by Command Complete with a status first: the return parameters after the
/// status, or why not.
fn call(opcode: u16, params: &[u8], ret: &mut [u8; btparse::EVENT_MAX]) -> Result<usize, &'static str> {
    let mut e = [0u8; btparse::EVENT_MAX];
    let n = cmd(opcode, params, &mut e)?;
    match btparse::event(&e[..n]) {
        Ok(Event::Complete { ret: r, .. }) if !r.is_empty() => {
            if r[0] != 0 {
                return Err("the controller answered with an error status");
            }
            ret[..r.len() - 1].copy_from_slice(&r[1..]);
            Ok(r.len() - 1)
        }
        Ok(Event::Status { status: 0, .. }) => Ok(0),
        Ok(Event::Status { .. }) => Err("the controller answered with an error status"),
        _ => Err("the controller's answer did not read"),
    }
}

fn hex2(b: u8) -> [u8; 2] {
    const H: &[u8; 16] = b"0123456789abcdef";
    [H[(b >> 4) as usize], H[(b & 15) as usize]]
}

/// Intel's legacy patch file name for a Read Version answer, as Linux's btintel forms it:
/// ibt-hw-<platform>.<variant>.<revision>-fw-<variant>.<revision>.<build>.<ww>.<yy>.bseq (hex, no padding).
fn intel_name(v: &[u8; 9], out: &mut [u8; 64]) -> usize {
    let mut n = 0usize;
    let mut put = |s: &[u8]| {
        for &c in s {
            if n < out.len() {
                out[n] = c;
                n += 1;
            }
        }
    };
    let mut num = |x: u8, put: &mut dyn FnMut(&[u8])| {
        let h = hex2(x);
        if h[0] == b'0' { put(&h[1..]) } else { put(&h) }
    };
    put(b"ibt-hw-");
    for (i, &x) in v[..3].iter().enumerate() {
        num(x, &mut put);
        put(if i < 2 { b"." } else { b"-fw-" });
    }
    for (i, &x) in v[3..8].iter().enumerate() {
        num(x, &mut put);
        if i < 4 {
            put(b".");
        }
    }
    put(b".bseq");
    n
}

/// The patch, sent as the vendor documents it: Manufacturer Mode on, each command of the file sent and its answer
/// compared with the event the file names, then Manufacturer Mode off with "patches activated". Any failure part
/// way leaves Manufacturer Mode with a reset and the patches NOT activated (architect's condition), and the chip
/// runs from ROM. True when every command was answered as the file says.
fn patch(file: &[u8], cmds: &mut usize, fail_at: &mut usize) -> bool {
    let mut ret = [0u8; btparse::EVENT_MAX];
    if call(0xFC11, &[0x01, 0x00], &mut ret).is_err() {
        return false;
    }
    let mut ok = btparse::bseq_check(file).is_ok();
    let (mut at, mut pending) = (0usize, false);
    let mut got = [0u8; btparse::EVENT_MAX];
    let mut got_n = 0usize;
    while ok {
        let Ok(Some((r, next))) = btparse::bseq_next(file, at) else { break };
        match r {
            Rec::Command(c) => {
                *cmds += 1;
                let opcode = u16::from_le_bytes([c[0], c[1]]);
                match cmd(opcode, &c[3..], &mut got) {
                    Ok(n) => got_n = n,
                    Err(_) => {
                        ok = false;
                        *fail_at = *cmds;
                    }
                }
                pending = true;
            }
            Rec::Event(e) => {
                // the first event after a command is the answer it must give, byte for byte
                if core::mem::replace(&mut pending, false) && (got_n != e.len() || got[..got_n] != *e) {
                    ok = false;
                    *fail_at = *cmds;
                }
            }
        }
        at = next;
    }
    // Manufacturer Mode off: 0x02 = reset and activate the patches, 0x01 = reset, patches not activated
    let _ = call(0xFC11, &[0x00, if ok { 0x02 } else { 0x01 }], &mut ret);
    ok
}

/// `bt` without a word: start the controller if it has not been, then say what it is.
fn start() -> bool {
    // SAFETY: shell context; INFO is written only here and in `gone`.
    let info = unsafe { &mut *addr_of_mut!(INFO) };
    if info.started {
        return true;
    }
    if !crate::xhci::bt_present() {
        crate::kprintln!("bt: no Bluetooth controller (USB class E0/01/01) was found; lsusb shows what is there");
        return false;
    }
    let mut r = [0u8; btparse::EVENT_MAX];
    let steps: [(&str, u16); 1] = [("HCI_Reset", 0x0C03)];
    for (name, op) in steps {
        if let Err(why) = call(op, &[], &mut r) {
            crate::kprintln!("bt: {} failed: {}", name, why);
            return false;
        }
    }
    match call(0x1001, &[], &mut r) {
        Ok(n) if n >= 8 => {
            info.hci = (r[0], u16::from_le_bytes([r[1], r[2]]));
            info.lmp = (r[3], u16::from_le_bytes([r[6], r[7]]));
            info.maker = u16::from_le_bytes([r[4], r[5]]);
        }
        Ok(_) => crate::kprintln!("bt: Read Local Version answered too short"),
        Err(why) => crate::kprintln!("bt: Read Local Version failed: {}", why),
    }
    match call(0x1009, &[], &mut r) {
        Ok(n) if n >= 6 => info.addr.copy_from_slice(&r[..6]),
        _ => crate::kprintln!("bt: Read BD_ADDR failed"),
    }
    if let Ok(n) = call(0x1005, &[], &mut r) {
        if n >= 7 {
            info.acl = (u16::from_le_bytes([r[0], r[1]]), u16::from_le_bytes([r[3], r[4]]));
        }
    }
    if info.acl.0 == 0 || info.acl.1 == 0 {
        if let Ok(n) = call(0x2002, &[], &mut r) {
            if n >= 3 {
                info.acl = (u16::from_le_bytes([r[0], r[1]]), r[2] as u16);
            }
        }
    }
    ACL_MAX_CREDITS.store(info.acl.1, Ordering::Release);
    let (vid, pid) = crate::xhci::bt_id();
    let intel = (vid == 0x8087 && INTEL_LEGACY.contains(&pid)) || (vid, pid) == TEST_ID;
    let intel_gen2 = vid == 0x8087 && INTEL_GEN2_TLV.contains(&pid);
    info.fw = "ROM (the controller's own)";
    if intel_gen2 {
        // AX211 / Gen-2 TLV path: probe TLV version (0xFC05 param [0xFF]) without running legacy .bseq patching.
        if call(0xFC05, &[0xFF], &mut r).is_ok() {
            crate::kprintln!("bt: Intel Gen-2 TLV controller {:04x}:{:04x} probed cleanly", vid, pid);
        }
        info.fw = "ROM (Intel Gen-2 TLV controller; no legacy .bseq patch needed)";
    } else if intel {
        match call(0xFC05, &[], &mut r) {
            Ok(n) if n >= 9 => {
                let mut v = [0u8; 9];
                v.copy_from_slice(&r[..9]);
                info.intel = Some(v);
                if v[8] != 0 {
                    info.fw = "already patched (the firmware's patch number is not 0)";
                } else {
                    let mut nb = [0u8; 64];
                    let nl = intel_name(&v, &mut nb);
                    let name = core::str::from_utf8(&nb[..nl]).unwrap_or("?");
                    match crate::fwdb::by_name(name) {
                        None => info.fw = "ROM (no patch file is listed for this exact version)",
                        Some(fw) => {
                            let (mut cmds, mut fail_at) = (0usize, 0usize);
                            let mut from = [0u8; 32];
                            let dev = crate::fwdb::Dev::UsbId { vendor: vid, product: pid };
                            match crate::fwdb::send(fw, dev, |bytes| patch(bytes, &mut cmds, &mut fail_at), &mut from) {
                                Ok(_) => {
                                    info.fw = "patched";
                                    info.patched = Some(fw.name);
                                    crate::kprintln!("bt: patch {}: {} commands, each answered as the file says; patches activated", fw.name, cmds);
                                }
                                Err(why) => {
                                    info.fw = "ROM (the patch was not applied)";
                                    if fail_at > 0 {
                                        crate::kprintln!("bt: patch {}: command {} was not answered as the file says; Manufacturer Mode left with a reset, patches not activated", fw.name, fail_at);
                                    }
                                    crate::kprintln!("bt: patch {}: {}", fw.name, why);
                                }
                            }
                        }
                    }
                }
            }
            _ => crate::kprintln!("bt: Intel Read Version failed"),
        }
    } else if vid != 0 && vid != 0x8087 && (vid, pid) != TEST_ID {
        info.fw = "ROM (vendor USB Bluetooth controller)";
    }
    info.started = true;
    true
}

fn maker_name(m: u16) -> &'static str {
    match m {
        2 => "Intel",
        15 => "Broadcom",
        29 => "Qualcomm",
        70 => "MediaTek",
        93 => "Realtek",
        0xFFFF => "test",
        _ => "",
    }
}

/// `bt` (status), `bt scan [seconds] [active]`, `bt connect <index|masked-prefix>`, `bt disconnect`, `bt stats`.
pub fn command(arg: &str) {
    let mut words = arg.split_whitespace();
    match words.next() {
        None => {
            if !start() {
                return;
            }
            // SAFETY: shell context; read after start().
            let i = unsafe { *addr_of!(INFO) };
            let (vid, pid) = crate::xhci::bt_id();
            let mut m = [0u8; 17];
            btparse::masked(&i.addr, &mut m);
            crate::kprintln!(
                "bt: controller {:04x}:{:04x} ({} {}), HCI {} rev {:#06x}, LMP {} subversion {:#06x}",
                vid, pid, maker_name(i.maker), i.maker, i.hci.0, i.hci.1, i.lmp.0, i.lmp.1
            );
            let addr = if i.addr == [0; 6] { "not read" } else { core::str::from_utf8(&m).unwrap_or("?") };
            crate::kprintln!(
                "bt: address {} (the maker half; the rest is never shown), ACL {} bytes x {}; never discoverable or connectable",
                addr, i.acl.0, i.acl.1
            );
            if let Some(v) = i.intel {
                crate::kprintln!(
                    "bt: Intel version: hw platform {:#04x} variant {:#04x} revision {:#04x}, fw variant {:#04x} revision {:#04x} build {} week {} year {}, patch {}",
                    v[0], v[1], v[2], v[3], v[4], v[5], v[6], v[7], v[8]
                );
            }
            crate::kprintln!("bt: firmware: {}", i.fw);
            if let Some(n) = i.patched {
                crate::kprintln!("bt: patch file: {}", n);
            }
            let h = CONN_HANDLE.load(Ordering::Acquire);
            if h != NO_HANDLE {
                // SAFETY: CONN_PEER_MASKED written only on connect in shell context.
                let peer = unsafe { core::str::from_utf8(&*addr_of!(CONN_PEER_MASKED)).unwrap_or("?") };
                crate::kprintln!(
                    "bt: link handle {:#06x} to {}, HOGP {}",
                    h, peer, if HOGP_ACTIVE.load(Ordering::Acquire) { "ready" } else { "idle" }
                );
            }
        }
        Some("scan") => scan(words),
        Some("connect") => connect(words),
        Some("disconnect") => disconnect(),
        Some("stats") => stats(),
        _ => crate::kprintln!("bt: bt | bt scan [seconds, at most 30] [active] | bt connect <index|masked-prefix> | bt disconnect | bt stats"),
    }
}

fn stats() {
    let flags: u64;
    // SAFETY: save RFLAGS and mask interrupts on this core while reading ASM/TABLE/REASM so timer IRQ cannot alias them.
    let (asm_ev, asm_drop, n, full, bad, l2_sdu, l2_drop) = unsafe {
        core::arch::asm!("pushfq; pop {}; cli", out(reg) flags);
        let a = &*addr_of!(ASM);
        let t = &*addr_of!(TABLE);
        let r = &*addr_of!(REASM);
        let snap = (a.events, a.dropped, t.n, t.full, t.bad, r.sdus, r.dropped);
        if flags & 0x200 != 0 {
            crate::cpu::sti();
        }
        snap
    };
    crate::kprintln!(
        "bt stats: {} events, {} dropped (bad length {}), {} unasked answers; last scan: {} devices kept, {} not kept (table full), {} reports that did not fit",
        asm_ev, asm_drop, BAD.load(Ordering::Relaxed), STRAY.load(Ordering::Relaxed), n, full, bad
    );
    let (px, py, pbtn, pclicks) = crate::xhci::pointer_state();
    crate::kprintln!(
        "bt acl: {} tx, {} rx packets, {} L2CAP SDUs ({} dropped, {} stray ATT), {}/{} credits; HOGP: {} reports, {} wheel notches, pointer at {},{}, buttons {:03b}, {} clicks",
        ACL_TX_PKTS.load(Ordering::Relaxed),
        ACL_RX_PKTS.load(Ordering::Relaxed),
        l2_sdu,
        l2_drop,
        ATT_STRAY.load(Ordering::Relaxed),
        ACL_CREDITS.load(Ordering::Acquire),
        ACL_MAX_CREDITS.load(Ordering::Acquire),
        HOGP_REPORTS.load(Ordering::Relaxed),
        HOGP_WHEEL.load(Ordering::Relaxed),
        px,
        py,
        pbtn,
        pclicks
    );
}

#[derive(Clone, Copy, PartialEq)]
enum WaitStop {
    Timeout,
    CtrlC,
    Disconnected,
}

/// Wait up to `ms` milliseconds using `timer::cycles()` / `timer::hz()` and `cpu::wfi()`,
/// checking Ctrl+C (`0x03`, when `allow_ctrlc`) and optionally active link loss.
fn wait_cycles(ms: u64, check_link: bool, allow_ctrlc: bool, mut done: impl FnMut() -> bool) -> Result<(), WaitStop> {
    let t0 = crate::timer::cycles();
    let hz = crate::timer::hz();
    let deadline = if hz > 0 { hz.saturating_mul(ms) / 1000 } else { 0 };
    let mut spins = 0u64;
    loop {
        service();
        if done() {
            return Ok(());
        }
        if check_link && CONN_HANDLE.load(Ordering::Acquire) == NO_HANDLE {
            return Err(WaitStop::Disconnected);
        }
        if allow_ctrlc && crate::uart::getc() == Some(0x03) {
            return Err(WaitStop::CtrlC);
        }
        if deadline > 0 {
            if crate::timer::cycles().wrapping_sub(t0) >= deadline {
                return Err(WaitStop::Timeout);
            }
        } else {
            spins += 1;
            if spins > ms.saturating_mul(10_000) {
                return Err(WaitStop::Timeout);
            }
        }
        crate::cpu::wfi();
    }
}

fn take_acl_credit() -> bool {
    ACL_CREDITS
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |c| if c > 0 { Some(c - 1) } else { None })
        .is_ok()
}

fn refund_acl_credit() {
    if CONN_HANDLE.load(Ordering::Acquire) == NO_HANDLE {
        return;
    }
    let max_c = ACL_MAX_CREDITS.load(Ordering::Acquire);
    let _ = ACL_CREDITS.fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
        Some(cur.saturating_add(1).min(max_c))
    });
}

fn send_acl(handle: u16, cid: u16, pdu: &[u8]) -> Result<(), &'static str> {
    // SAFETY: shell context; INFO.acl.0 is set at start().
    let acl_mtu = unsafe { (*addr_of!(INFO)).acl.0 as usize }.clamp(27, 1021);
    let mut err: Option<&'static str> = None;
    let ok = bt_l2cap::fragment_acl(handle, cid, pdu, acl_mtu, |pkt| {
        match wait_cycles(2000, true, true, || crate::xhci::bt_acl_can_send() && take_acl_credit()) {
            Ok(()) => {
                if !crate::xhci::bt_acl_send(pkt) {
                    refund_acl_credit();
                    err = Some("the controller refused the ACL packet");
                    false
                } else {
                    ACL_TX_PKTS.fetch_add(1, Ordering::Relaxed);
                    true
                }
            }
            Err(WaitStop::Disconnected) => {
                err = Some("the peer disconnected");
                false
            }
            Err(WaitStop::CtrlC) => {
                err = Some("cancelled");
                false
            }
            Err(WaitStop::Timeout) => {
                err = Some("timed out waiting for controller ACL buffer credits");
                false
            }
        }
    });
    if ok {
        Ok(())
    } else {
        Err(err.unwrap_or("ACL send failed"))
    }
}

fn disconnect_handle(handle: u16) {
    HOGP_ACTIVE.store(false, Ordering::Release);
    if handle == NO_HANDLE {
        return;
    }
    DISCONN_DONE.store(false, Ordering::Release);
    let mut r = [0u8; btparse::EVENT_MAX];
    let mut p = [0u8; 3];
    p[0..2].copy_from_slice(&handle.to_le_bytes());
    p[2] = 0x13; // Remote User Terminated Connection
    if call(0x0406, &p, &mut r).is_ok() {
        let _ = wait_cycles(2000, false, false, || DISCONN_DONE.load(Ordering::Acquire));
    }
    CONN_HANDLE.store(NO_HANDLE, Ordering::Release);
    ACL_CREDITS.store(0, Ordering::Release);
    SIG_PENDING.store(false, Ordering::Release);
    SMP_REJECT_PENDING.store(false, Ordering::Release);
    // SAFETY: disconnected; timer IRQ no longer routes ACL for this handle.
    unsafe {
        (*addr_of_mut!(REASM)).reset();
        HOGP_MAP = HogpMap::EMPTY;
    }
}

fn disconnect() {
    let h = CONN_HANDLE.load(Ordering::Acquire);
    if h == NO_HANDLE {
        crate::kprintln!("bt disconnect: not connected");
        return;
    }
    disconnect_handle(h);
    crate::kprintln!("bt: disconnected");
}

fn eq_ascii_ignore_case(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(&x, &y)| x.to_ascii_lowercase() == y.to_ascii_lowercase())
}

fn print_scan_choices(t: &Table) {
    for (idx, d) in t.dev[..t.n].iter().enumerate() {
        if d.kind == 0 {
            continue;
        }
        let mut m = [0u8; 17];
        btparse::masked(&d.addr, &mut m);
        crate::kprintln!(
            "  [{}] {}  {}  appearance {:#08x}",
            idx,
            core::str::from_utf8(&m).unwrap_or("?"),
            if d.kind == 1 { "LE public" } else { "LE random" },
            d.class
        );
    }
}

fn connect<'a>(mut words: impl Iterator<Item = &'a str>) {
    if !start() {
        return;
    }
    if !crate::xhci::bt_acl_ready() {
        crate::kprintln!("bt connect: controller has no bulk ACL endpoints");
        return;
    }
    if CONN_HANDLE.load(Ordering::Acquire) != NO_HANDLE {
        crate::kprintln!("bt connect: already connected (type `bt disconnect` first)");
        return;
    }
    // SAFETY: SCANNING is off in shell context, so TABLE is quiescent.
    let t = unsafe { &*addr_of!(TABLE) };
    let Some(target) = words.next() else {
        crate::kprintln!("bt connect: usage: bt connect <index|masked-prefix>");
        print_scan_choices(t);
        return;
    };
    if t.n == 0 {
        crate::kprintln!("bt connect: scan table is empty (run `bt scan` first)");
        return;
    }
    let chosen = if let Ok(idx) = target.parse::<usize>() {
        if idx >= t.n {
            crate::kprintln!("bt connect: index {} out of range (0..{})", idx, t.n);
            return;
        }
        if t.dev[idx].kind == 0 {
            crate::kprintln!("bt connect: device [{}] is classic BR/EDR; only BLE devices are supported", idx);
            return;
        }
        t.dev[idx]
    } else {
        let tb = target.as_bytes();
        let clean = tb.strip_suffix(b":--:--:--").unwrap_or(tb);
        if clean.len() < 2 || clean.len() > 8 || !clean.iter().all(|&c| c.is_ascii_hexdigit() || c == b':') {
            crate::kprintln!("bt connect: invalid masked prefix `{}`; pick an index or maker prefix (e.g. c0:b0:a0)", target);
            return;
        }
        let mut matches = [0usize; btparse::TABLE_MAX];
        let mut nmatch = 0usize;
        for (idx, d) in t.dev[..t.n].iter().enumerate() {
            if d.kind == 0 {
                continue;
            }
            let mut m = [0u8; 17];
            btparse::masked(&d.addr, &mut m);
            if m.len() >= clean.len() && eq_ascii_ignore_case(&m[..clean.len()], clean) {
                matches[nmatch] = idx;
                nmatch += 1;
            }
        }
        if nmatch == 0 {
            crate::kprintln!("bt connect: no scanned LE device matches `{}`", target);
            return;
        }
        if nmatch > 1 {
            crate::kprintln!("bt connect: ambiguous prefix ({} scanned devices match); pick the scan index:", nmatch);
            for &idx in &matches[..nmatch] {
                let d = &t.dev[idx];
                let mut m = [0u8; 17];
                btparse::masked(&d.addr, &mut m);
                crate::kprintln!(
                    "  [{}] {}  {}  appearance {:#08x}",
                    idx,
                    core::str::from_utf8(&m).unwrap_or("?"),
                    if d.kind == 1 { "LE public" } else { "LE random" },
                    d.class
                );
            }
            return;
        }
        t.dev[matches[0]]
    };

    let mut masked_peer = [0u8; 17];
    btparse::masked(&chosen.addr, &mut masked_peer);
    let masked_str = core::str::from_utf8(&masked_peer).unwrap_or("?");
    let max_credits = ACL_MAX_CREDITS.load(Ordering::Acquire);
    if max_credits == 0 {
        crate::kprintln!("bt connect: controller reported 0 ACL buffer credits");
        return;
    }

    let mut params = [0u8; 25];
    params[0..2].copy_from_slice(&0x0060u16.to_le_bytes()); // LE_Scan_Interval (60 ms)
    params[2..4].copy_from_slice(&0x0030u16.to_le_bytes()); // LE_Scan_Window (30 ms)
    params[4] = 0x00; // Initiator_Filter_Policy
    params[5] = if chosen.kind == 1 { 0x00 } else { 0x01 };
    params[6..12].copy_from_slice(&chosen.addr);
    params[12] = 0x00; // Own_Address_Type = Public
    params[13..15].copy_from_slice(&0x0006u16.to_le_bytes()); // Conn_Interval_Min (7.5 ms)
    params[15..17].copy_from_slice(&0x000Cu16.to_le_bytes()); // Conn_Interval_Max (15 ms)
    params[17..19].copy_from_slice(&0x0000u16.to_le_bytes()); // Max_Latency
    params[19..21].copy_from_slice(&0x00C8u16.to_le_bytes()); // Supervision_Timeout (2.0 s)

    CONN_DONE.store(false, Ordering::Relaxed);
    CONN_WAIT.store(true, Ordering::Release);
    let mut r = [0u8; btparse::EVENT_MAX];
    if let Err(why) = call(0x200D, &params, &mut r) {
        CONN_WAIT.store(false, Ordering::Release);
        crate::kprintln!("bt connect: LE Create Connection failed: {}", why);
        return;
    }
    match wait_cycles(5000, false, true, || CONN_DONE.load(Ordering::Acquire)) {
        Ok(()) => {}
        Err(stop) => {
            crate::kprintln!(
                "bt connect: {} (cancelling 0x200e)",
                if stop == WaitStop::CtrlC { "cancelled" } else { "timed out in 5 s" }
            );
            let _ = cmd(0x200E, &[], &mut r);
            let _ = wait_cycles(2000, false, false, || CONN_DONE.load(Ordering::Acquire));
            CONN_WAIT.store(false, Ordering::Release);
            // SAFETY: CONN_DONE (if set) wrote CONN_RES before Release.
            let (st, h, _, _) = unsafe { *addr_of!(CONN_RES) };
            if CONN_DONE.load(Ordering::Acquire) && st == 0 && h <= 0x0EFF {
                disconnect_handle(h);
            }
            return;
        }
    }
    CONN_WAIT.store(false, Ordering::Release);
    // SAFETY: CONN_DONE (Acquire) guarantees IRQ finished writing CONN_RES.
    let (status, handle, _, _) = unsafe { *addr_of!(CONN_RES) };
    if status != 0 || handle > 0x0EFF {
        crate::kprintln!("bt connect: controller refused connection (status {:#04x})", status);
        return;
    }
    // SAFETY: shell context while connected.
    unsafe {
        *addr_of_mut!(CONN_PEER_MASKED) = masked_peer;
    }
    // SAFETY: INFO.acl read after start().
    let acl_sz = unsafe { (*addr_of!(INFO)).acl.0 };
    crate::kprintln!(
        "bt: LE connected to {} (handle {:#06x}, ACL {} bytes x {} credits)",
        masked_str, handle, acl_sz, max_credits
    );

    let mut client = HogpClient::new();
    let mut tx_buf = [0u8; 32];
    let mut act = client.start(&mut tx_buf);
    let mut map_published = false;
    loop {
        match act {
            bt_gatt::Action::SendReq(n) => {
                if !map_published && client.ready_for_notifications() {
                    if let Some(m) = client.hogp_map() {
                        // SAFETY: HOGP_ACTIVE is false until Release store below.
                        unsafe {
                            *addr_of_mut!(HOGP_MAP) = m;
                            BT_LAST_NS = crate::timer::cycles();
                            BT_REM = (0, 0);
                        }
                        HOGP_ACTIVE.store(true, Ordering::Release);
                        map_published = true;
                    }
                }
                ATT_REPLIED.store(false, Ordering::Relaxed);
                ATT_WAIT.store(true, Ordering::Release);
                if let Err(why) = send_acl(handle, bt_l2cap::CID_ATT, &tx_buf[..n]) {
                    ATT_WAIT.store(false, Ordering::Release);
                    crate::kprintln!("bt: GATT request failed: {}", why);
                    disconnect_handle(handle);
                    return;
                }
                match wait_cycles(5000, true, true, || ATT_REPLIED.load(Ordering::Acquire)) {
                    Ok(()) => {
                        ATT_WAIT.store(false, Ordering::Release);
                        // SAFETY: ATT_REPLIED (Acquire) guarantees IRQ finished writing ATT_REPLY.
                        let (buf, len) = unsafe { (&(*addr_of!(ATT_REPLY)).0, (*addr_of!(ATT_REPLY)).1) };
                        act = client.on_att(&buf[..len], &mut tx_buf);
                    }
                    Err(stop) => {
                        ATT_WAIT.store(false, Ordering::Release);
                        let why = match stop {
                            WaitStop::CtrlC => "cancelled",
                            WaitStop::Disconnected => "peer disconnected",
                            WaitStop::Timeout => "ATT request timed out in 5 s",
                        };
                        crate::kprintln!("bt: GATT aborted: {}", why);
                        disconnect_handle(handle);
                        return;
                    }
                }
            }
            bt_gatt::Action::SendCmd(n) => {
                if !map_published && client.ready_for_notifications() {
                    if let Some(m) = client.hogp_map() {
                        // SAFETY: HOGP_ACTIVE is false until Release store below.
                        unsafe {
                            *addr_of_mut!(HOGP_MAP) = m;
                            BT_LAST_NS = crate::timer::cycles();
                            BT_REM = (0, 0);
                        }
                        HOGP_ACTIVE.store(true, Ordering::Release);
                        map_published = true;
                    }
                }
                if let Err(why) = send_acl(handle, bt_l2cap::CID_ATT, &tx_buf[..n]) {
                    crate::kprintln!("bt: GATT command failed: {}", why);
                    disconnect_handle(handle);
                    return;
                }
                act = client.advance(&mut tx_buf);
            }
            bt_gatt::Action::Ready => {
                if !map_published {
                    if let Some(m) = client.hogp_map() {
                        // SAFETY: HOGP_ACTIVE is false until Release store below.
                        unsafe {
                            *addr_of_mut!(HOGP_MAP) = m;
                            BT_LAST_NS = crate::timer::cycles();
                            BT_REM = (0, 0);
                        }
                        HOGP_ACTIVE.store(true, Ordering::Release);
                    }
                }
                if let Some(rel) = client.rel() {
                    crate::kprintln!(
                        "bt: HOGP mouse ready (report id {}, {} buttons, x {} bits, y {} bits{})",
                        rel.id,
                        rel.nbtn,
                        rel.x.size,
                        rel.y.size,
                        if rel.wheel.size > 0 { ", wheel" } else { "" }
                    );
                }
                return;
            }
            bt_gatt::Action::Failed(msg) => {
                crate::kprintln!("bt: {}", msg);
                disconnect_handle(handle);
                return;
            }
        }
    }
}

/// Names to the serial line too only under the test rig.
fn names_on_serial() -> bool {
    crate::qemu::fw_cfg_file(b"opt/afrisovera/bt-names-serial")
}

fn scan<'a>(mut words: impl Iterator<Item = &'a str>) {
    let mut secs = 5u64;
    let mut active = false;
    for w in words.by_ref() {
        match w {
            "active" => active = true,
            n => match n.parse::<u64>() {
                Ok(s) if (1..=30).contains(&s) => secs = s,
                _ => {
                    crate::kprintln!("bt scan: seconds from 1 to 30, then `active` if wanted");
                    return;
                }
            },
        }
    }
    if !start() {
        return;
    }
    let mut r = [0u8; btparse::EVENT_MAX];
    // SAFETY: SCANNING is off, so the interrupt does not touch TABLE.
    unsafe { (*addr_of_mut!(TABLE)).clear() };
    // reports can follow the controller's answer at once, so the table takes them from before the scan starts
    SCANNING.store(true, Ordering::Release);
    // LE scan parameters: passive (0) or active (1), interval and window 10 ms, our public address, no filter
    let le = call(0x200B, &[active as u8, 0x10, 0x00, 0x10, 0x00, 0x00, 0x00], &mut r).is_ok()
        && call(0x200C, &[0x01, 0x01], &mut r).is_ok();
    // a classic inquiry transmits, so only with `active`: the general inquiry access code, length in 1.28 s units
    let inq = active && call(0x0401, &[0x33, 0x8B, 0x9E, ((secs * 100 / 128) as u8).clamp(1, 0x30), 0x00], &mut r).is_ok();
    crate::kprintln!(
        "bt scan: {} s, {}{}",
        secs,
        if le { if active { "LE active (scan requests sent)" } else { "LE passive (listening only)" } } else { "no LE scan (the controller refused it)" },
        if active { if inq { " and a classic inquiry" } else { "; the classic inquiry was refused" } } else { "" }
    );
    let t0 = crate::sched::ticks();
    while crate::sched::ticks().wrapping_sub(t0) < secs * 100 {
        crate::cpu::wfi();
    }
    SCANNING.store(false, Ordering::Release);
    if le {
        let _ = call(0x200C, &[0x00, 0x00], &mut r);
    }
    if inq {
        let _ = call(0x0402, &[], &mut r); // Inquiry Cancel (an inquiry already over answers with an error: fine)
    }
    // SAFETY: SCANNING is off again: the interrupt no longer writes TABLE.
    let t = unsafe { &*addr_of!(TABLE) };
    crate::kprintln!("bt scan: {} device(s) seen{}; everything switched off again", t.n, if t.full > 0 { " (more than 32: not all kept)" } else { "" });
    let serial = names_on_serial();
    for d in &t.dev[..t.n] {
        let mut m = [0u8; 17];
        btparse::masked(&d.addr, &mut m);
        let kind = match d.kind {
            0 => "classic",
            1 => "LE public",
            _ => "LE random",
        };
        crate::kprintln!(
            "  {}  {:<9}  RSSI {:>4}  {} {:#08x}",
            core::str::from_utf8(&m).unwrap_or("?"), kind, d.rssi,
            if d.kind == 0 { "class" } else { "appearance" }, d.class
        );
        if d.name_len > 0 {
            let name = core::str::from_utf8(&d.name[..d.name_len]).unwrap_or("?");
            if serial {
                crate::kprintln!("      name: {}", name);
            } else {
                crate::uart::screen_fmt(format_args!("      name: {}\n", name));
            }
        }
    }
    if !serial && t.dev[..t.n].iter().any(|d| d.name_len > 0) {
        crate::kprintln!("bt scan: the names are on the screen only (never in the report or a file)");
    }
}
