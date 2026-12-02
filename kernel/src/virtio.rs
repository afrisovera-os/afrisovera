//! virtio-mmio bus enumeration + a **virtio-sound** driver (bring-up).
//!
//! The QEMU `virt` machine always instantiates 32 `virtio-mmio` transport slots
//! at `0x0a00_0000` (stride `0x200`). Each slot advertises a device via memory-
//! mapped registers; an empty slot reports device id 0. This module walks those
//! slots, identifies what is attached, and — for the audio device — performs the
//! virtio initialization handshake (reset → ACKNOWLEDGE → DRIVER → feature
//! negotiation → FEATURES_OK) so Asili Voice has a real device to talk to.
//!
//! Scope of *this* milestone (2.20): **detect + negotiate**. The device is found,
//! features are agreed, and its four virtqueues (control/event/tx/rx) are sized.
//! Actual PCM streaming (setting up the descriptor rings and pushing audio frames
//! so `speak()` makes sound into the `wav` audiodev) is the next milestone (2.21).
//! Everything here is honest bring-up: no queue is driven yet, so no sound plays.
//!
//! The virtio-mmio register layout and status bits follow the VIRTIO 1.x spec.

use core::ptr::{addr_of, addr_of_mut, read_volatile, write_volatile}; #[cfg(not(target_arch = "aarch64"))] #[path = "pc/virtio_pci.rs"] mod pci; #[cfg(not(target_arch = "aarch64"))] pub use pci::{emu_attach_wifi, emu_poll, init, lsvirtio}; #[cfg(not(target_arch = "aarch64"))] use pci::{dsb, r, w};

const VIRTIO_MMIO_BASE: u64 = crate::board::VIRTIO_MMIO_BASE;
const VIRTIO_MMIO_STRIDE: u64 = 0x200;
const VIRTIO_MMIO_SLOTS: usize = 32;
const VIRTIO_MAGIC: u32 = 0x7472_6976; // "virt" little-endian

// --- virtio-mmio register offsets (VIRTIO 1.x, "modern" v2) ---
const R_MAGIC: u64 = 0x000;
const R_VERSION: u64 = 0x004;
const R_DEVICE_ID: u64 = 0x008;
const R_DEVICE_FEATURES: u64 = 0x010;
const R_DEVICE_FEATURES_SEL: u64 = 0x014;
const R_DRIVER_FEATURES: u64 = 0x020;
const R_DRIVER_FEATURES_SEL: u64 = 0x024;
const R_QUEUE_SEL: u64 = 0x030;
const R_QUEUE_NUM_MAX: u64 = 0x034;
const R_QUEUE_NUM: u64 = 0x038;
const R_QUEUE_READY: u64 = 0x044;
const R_QUEUE_NOTIFY: u64 = 0x050;
const R_STATUS: u64 = 0x070;
const R_QUEUE_DESC_LOW: u64 = 0x080;
const R_QUEUE_DESC_HIGH: u64 = 0x084;
const R_QUEUE_DRIVER_LOW: u64 = 0x090;
const R_QUEUE_DRIVER_HIGH: u64 = 0x094;
const R_QUEUE_DEVICE_LOW: u64 = 0x0a0;
const R_QUEUE_DEVICE_HIGH: u64 = 0x0a4;

// --- device status bits ---
const S_ACK: u32 = 1;
const S_DRIVER: u32 = 2;
const S_DRIVER_OK: u32 = 4;
const S_FEATURES_OK: u32 = 8;
const S_FAILED: u32 = 128;

const DEV_SOUND: u32 = 25; // virtio device id for sound
const DEV_NET: u32 = 1; // virtio device id for network
const DEV_BLK: u32 = 2; // virtio device id for block storage
const DEV_RNG: u32 = 4; // virtio device id for entropy (VIRTIO_ID_ENTROPY)
const R_CONFIG: u64 = 0x100; // device-specific config space

// Base address of the negotiated virtio-sound device, or 0 if none.
static mut SOUND_BASE: u64 = 0;
// Max descriptors reported for the tx (playback) queue — used by the streaming
// milestone; recorded here at negotiation time.
static mut SOUND_TXQ_MAX: u32 = 0;

#[inline] #[cfg(target_arch = "aarch64")]
unsafe fn r(base: u64, off: u64) -> u32 {
    read_volatile((base + off) as *const u32)
}
#[inline] #[cfg(target_arch = "aarch64")]
unsafe fn w(base: u64, off: u64, v: u32) {
    write_volatile((base + off) as *mut u32, v);
}

fn dev_name(id: u32) -> &'static str {
    match id {
        1 => "virtio-net",
        2 => "virtio-blk",
        3 => "virtio-console",
        4 => "virtio-rng",
        16 => "virtio-gpu",
        18 => "virtio-input",
        19 => "virtio-crypto",
        25 => "virtio-sound",
        _ => "virtio-dev",
    }
}
#[cfg(target_arch = "aarch64")]
/// Walk the virtio-mmio bus, log every attached device, and negotiate with the
/// sound device if present. Registers findings in the Asili device manager.
pub fn init() {
    if VIRTIO_MMIO_BASE == 0 {
        return;
    }
    let mut found = 0;
    for i in 0..VIRTIO_MMIO_SLOTS {
        let base = VIRTIO_MMIO_BASE + (i as u64) * VIRTIO_MMIO_STRIDE;
        // SAFETY: the whole [0,1GiB) window is device-mapped (paging.rs).
        let magic = unsafe { r(base, R_MAGIC) };
        if magic != VIRTIO_MAGIC {
            continue; // not a virtio-mmio transport
        }
        let devid = unsafe { r(base, R_DEVICE_ID) };
        if devid == 0 {
            continue; // slot present but no device bound
        }
        found += 1;
        let ver = unsafe { r(base, R_VERSION) };
        crate::kprintln!(
            "[virtio] slot {} @ {:#010x}: {} (id={}, v{})",
            i,
            base,
            dev_name(devid),
            devid,
            ver
        );
        if devid == DEV_SOUND {
            let ok = sound_negotiate(base, ver);
            // SAFETY: single-threaded bring-up.
            unsafe {
                SOUND_BASE = if ok { base } else { 0 };
            }
            crate::asili::register("virtio-sound", crate::asili::Class::Audio, base, ok);
        } else if devid == DEV_NET {
            let ok = net_setup(base);
            crate::asili::register("virtio-net", crate::asili::Class::Net, base, ok);
        } else if devid == DEV_BLK {
            let ok = blk_setup(base);
            crate::asili::register("virtio-blk", crate::asili::Class::Storage, base, ok);
        } else if devid == DEV_RNG {
            let ok = rng_setup(base);
            crate::asili::register("virtio-rng", crate::asili::Class::Entropy, base, ok);
        } else {
            crate::asili::register(dev_name(devid), crate::asili::Class::Firmware, base, true);
        }
    }
    if found == 0 {
        crate::kprintln!("[virtio] no virtio-mmio devices present (add -device virtio-sound-device)");
    }
}
#[cfg(target_arch = "aarch64")]
/// Read-only enumeration of the virtio-mmio transport slots (the `lsvirtio` shell
/// command). Walks all slots, prints each one that advertises a real transport
/// (magic == "virt") and a bound device (id != 0), and reports the total. Does not
/// touch device state -- pure discovery, safe to run at any time.
pub fn lsvirtio() {
    if VIRTIO_MMIO_BASE == 0 {
        crate::kprintln!("lsvirtio: 0 virtio device(s) present");
        return;
    }
    let mut found = 0;
    for i in 0..VIRTIO_MMIO_SLOTS {
        let base = VIRTIO_MMIO_BASE + (i as u64) * VIRTIO_MMIO_STRIDE;
        // SAFETY: the whole [0,1GiB) window is device-mapped on both boards.
        let magic = unsafe { r(base, R_MAGIC) };
        if magic != VIRTIO_MAGIC {
            continue; // not a virtio-mmio transport
        }
        let devid = unsafe { r(base, R_DEVICE_ID) };
        if devid == 0 {
            continue; // slot present but no device bound
        }
        found += 1;
        crate::kprintln!(
            "lsvirtio: slot {} @ {:#010x} id {} ({})",
            i,
            base,
            devid,
            dev_name(devid)
        );
    }
    crate::kprintln!("lsvirtio: {} virtio device(s) present", found);
}

/// Run the virtio init handshake with the sound device through FEATURES_OK, and
/// report its virtqueue sizes. Returns true if the device accepted our features.
fn sound_negotiate(base: u64, ver: u32) -> bool {
    // SAFETY: MMIO on a detected virtio-sound device; single-threaded bring-up.
    unsafe {
        w(base, R_STATUS, 0); // reset
        let mut status = S_ACK;
        w(base, R_STATUS, status); // ACKNOWLEDGE: we noticed the device
        status |= S_DRIVER;
        w(base, R_STATUS, status); // DRIVER: we know how to drive it

        // Read the device's feature bits (two 32-bit banks).
        w(base, R_DEVICE_FEATURES_SEL, 0);
        let feat_lo = r(base, R_DEVICE_FEATURES);
        w(base, R_DEVICE_FEATURES_SEL, 1);
        let feat_hi = r(base, R_DEVICE_FEATURES);

        // Accept only VIRTIO_F_VERSION_1 (feature bit 32) on modern transports;
        // a v2 device rejects FEATURES_OK unless the driver acks version 1.
        w(base, R_DRIVER_FEATURES_SEL, 0);
        w(base, R_DRIVER_FEATURES, 0);
        w(base, R_DRIVER_FEATURES_SEL, 1);
        w(base, R_DRIVER_FEATURES, if ver >= 2 { 1 } else { 0 });

        status |= S_FEATURES_OK;
        w(base, R_STATUS, status);
        let back = r(base, R_STATUS);
        if back & S_FEATURES_OK == 0 {
            crate::kprintln!("[virtio-sound] FEATURES_OK rejected (status={:#x})", back);
            w(base, R_STATUS, S_FAILED);
            return false;
        }

        // Size the four standard virtio-sound queues: control, event, tx, rx.
        let mut qmax = [0u32; 4];
        for (q, slot) in qmax.iter_mut().enumerate() {
            w(base, R_QUEUE_SEL, q as u32);
            *slot = r(base, R_QUEUE_NUM_MAX);
        }
        SOUND_TXQ_MAX = qmax[2];
        crate::kprintln!(
            "[virtio-sound] negotiated: features={:#010x}{:08x}, queues ctrl/event/tx/rx max={}/{}/{}/{}",
            feat_hi,
            feat_lo,
            qmax[0],
            qmax[1],
            qmax[2],
            qmax[3]
        );
        crate::kprintln!(
            "[virtio-sound] device ready to negotiate PCM (streaming = milestone 2.21)"
        );
        // DRIVER_OK is deliberately withheld until the queues are set up (2.21).
        true
    }
}

/// Whether a virtio-sound device was found and successfully negotiated.
pub fn sound_present() -> bool {
    // SAFETY: scalar read of bring-up state.
    unsafe { SOUND_BASE != 0 }
}

/// Base MMIO address of the negotiated sound device (0 if none). For 2.21.
pub fn sound_base() -> u64 {
    // SAFETY: scalar read.
    unsafe { SOUND_BASE }
}

/// Max descriptors on the playback (tx) queue, recorded at negotiation. For 2.21.
#[allow(dead_code)]
pub fn sound_txq_max() -> u32 {
    // SAFETY: scalar read.
    unsafe { SOUND_TXQ_MAX }
}

// ===========================================================================
// Milestone 2.21: split virtqueues + virtio-sound PCM streaming.
//
// We drive two of the device's queues by hand: the control queue (index 0) to
// configure/prepare/start a PCM stream, and the tx queue (index 2) to hand it
// audio frames. Each queue is a classic VIRTIO "split" virtqueue: a descriptor
// table plus a driver-owned "avail" ring and a device-owned "used" ring, all in
// Normal DRAM (identity-mapped, so VA == PA — the address we put in a descriptor
// is the physical address the device DMAs). QEMU is cache-coherent for virtio, so
// a `dsb` for ordering is enough; no cache maintenance is needed.
// ===========================================================================

const QSZ: usize = 8; // descriptors per queue (<= QueueNumMax)
const F_NEXT: u16 = 1; // VIRTQ_DESC_F_NEXT: descriptor chains to `next`
const F_WRITE: u16 = 2; // VIRTQ_DESC_F_WRITE: device-writable (else device-readable)

// virtio-sound control request codes and status.
const R_PCM_SET_PARAMS: u32 = 0x0101;
const R_PCM_PREPARE: u32 = 0x0102;
const R_PCM_START: u32 = 0x0104;
const SND_S_OK: u32 = 0x8000;
// PCM format / rate enum values.
const FMT_S16: u8 = 5;
const RATE_44100: u8 = 6;
const RATE_HZ: u32 = 44100;

#[derive(Clone, Copy)]
#[repr(C)]
struct Desc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}
#[repr(C, align(16))]
struct DescTable {
    d: [Desc; QSZ],
}
#[repr(C, align(16))]
struct AvailRing {
    flags: u16,
    idx: u16,
    ring: [u16; QSZ],
}
#[derive(Clone, Copy)]
#[repr(C)]
struct UsedElem {
    id: u32,
    len: u32,
}
#[repr(C, align(16))]
struct UsedRing {
    flags: u16,
    idx: u16,
    ring: [UsedElem; QSZ],
}

const DESC0: Desc = Desc { addr: 0, len: 0, flags: 0, next: 0 };

// Control queue (index 0) backing store.
static mut CTRL_DESC: DescTable = DescTable { d: [DESC0; QSZ] };
static mut CTRL_AVAIL: AvailRing = AvailRing { flags: 0, idx: 0, ring: [0; QSZ] };
static mut CTRL_USED: UsedRing = UsedRing { flags: 0, idx: 0, ring: [UsedElem { id: 0, len: 0 }; QSZ] };
// Tx / playback queue (index 2) backing store.
static mut TX_DESC: DescTable = DescTable { d: [DESC0; QSZ] };
static mut TX_AVAIL: AvailRing = AvailRing { flags: 0, idx: 0, ring: [0; QSZ] };
static mut TX_USED: UsedRing = UsedRing { flags: 0, idx: 0, ring: [UsedElem { id: 0, len: 0 }; QSZ] };

// DMA buffers (device-visible).
static mut REQ_BUF: [u8; 32] = [0; 32]; // control request (device-readable)
static mut RESP_BUF: [u8; 32] = [0; 32]; // control response (device-writable)
static mut XFER_HDR: [u8; 4] = [0; 4]; // tx: stream_id header
static mut TX_STATUS: [u8; 8] = [0; 8]; // tx: per-buffer status (device-writable)
const PERIOD_BYTES: u32 = 4096; // one period = 1024 stereo S16 frames
static mut PCM_BUF: [u8; PERIOD_BYTES as usize] = [0; PERIOD_BYTES as usize];
// 3.370 (design-3.367 (B)): streaming playback state. PCM_FILL is how many
// stereo frames are staged in PCM_BUF but not yet handed to the device, so a
// caller may push samples in ARBITRARY chunk sizes and still submit whole
// periods; PCM_PERIODS is the running period index, used only in the abort line.
static mut PCM_FILL: usize = 0;
static mut PCM_PERIODS: usize = 0;

static mut PHASE: u32 = 0; // tone phase, persists across periods for continuity
static mut STARTED: bool = false; // PCM stream configured + started once

/// A used ring's index, read before anything the device wrote with it (the ring audit, ARCHITECT_REVIEWS 14 Nov
/// 2026): the index first, then an Acquire fence, so no later read of a used element or a response buffer can
/// see memory older than the index promised. ARM may reorder two loads; x86 does not, and there the fence only
/// keeps the compiler from moving them.
#[inline]
unsafe fn used_idx(p: *const u16) -> u16 {
    let i = read_volatile(p);
    core::sync::atomic::fence(core::sync::atomic::Ordering::Acquire);
    i
}

#[inline] #[cfg(target_arch = "aarch64")]
unsafe fn dsb() {
    core::arch::asm!("dsb sy", options(nostack, preserves_flags));
}
#[inline]
unsafe fn wr32(buf: *mut u8, off: usize, v: u32) {
    let b = v.to_le_bytes();
    for i in 0..4 {
        write_volatile(buf.add(off + i), b[i]);
    }
}
#[inline]
unsafe fn rd32(buf: *const u8, off: usize) -> u32 {
    let mut b = [0u8; 4];
    for i in 0..4 {
        b[i] = read_volatile(buf.add(off + i));
    }
    u32::from_le_bytes(b)
}

/// Point a virtio-mmio queue's registers at our split-ring backing store.
unsafe fn queue_setup(base: u64, qidx: u32, desc: u64, avail: u64, used: u64) {
    w(base, R_QUEUE_SEL, qidx);
    w(base, R_QUEUE_READY, 0);
    w(base, R_QUEUE_NUM, QSZ as u32);
    w(base, R_QUEUE_DESC_LOW, desc as u32);
    w(base, R_QUEUE_DESC_HIGH, (desc >> 32) as u32);
    w(base, R_QUEUE_DRIVER_LOW, avail as u32);
    w(base, R_QUEUE_DRIVER_HIGH, (avail >> 32) as u32);
    w(base, R_QUEUE_DEVICE_LOW, used as u32);
    w(base, R_QUEUE_DEVICE_HIGH, (used >> 32) as u32);
    w(base, R_QUEUE_READY, 1);
}

/// Submit a REQ_BUF→RESP_BUF request on the control queue, wait for the device,
/// and return the status code it wrote (SND_S_OK on success).
unsafe fn ctrl_request(base: u64, req_len: u32, resp_len: u32) -> u32 {
    let dt = addr_of_mut!(CTRL_DESC) as *mut Desc;
    write_volatile(
        dt.add(0),
        Desc { addr: addr_of_mut!(REQ_BUF) as u64, len: req_len, flags: F_NEXT, next: 1 },
    );
    write_volatile(
        dt.add(1),
        Desc { addr: addr_of_mut!(RESP_BUF) as u64, len: resp_len, flags: F_WRITE, next: 0 },
    );
    let avail = addr_of_mut!(CTRL_AVAIL);
    let idx = read_volatile(addr_of!((*avail).idx));
    let ring0 = addr_of_mut!((*avail).ring) as *mut u16;
    write_volatile(ring0.add((idx as usize) % QSZ), 0u16); // head descriptor = 0
    dsb();
    write_volatile(addr_of_mut!((*avail).idx), idx.wrapping_add(1));
    dsb();
    let prev = used_idx(addr_of!(CTRL_USED.idx));
    w(base, R_QUEUE_NOTIFY, 0);
    // Bound the wait to ~50ms of real time (CNTPCT), not a raw spin count: a slow
    // or unresponsive sound control queue must NOT stall the interactive shell for
    // multiple seconds. The normal path completes in microseconds.
    let start = crate::timer::cycles();
    let deadline = (crate::timer::hz() / 20).max(1);
    while used_idx(addr_of!(CTRL_USED.idx)) == prev {
        if crate::timer::cycles().wrapping_sub(start) > deadline {
            crate::kprintln!("[virtio-sound] control queue timeout");
            return 0;
        }
        core::hint::spin_loop();
    }
    rd32(addr_of_mut!(RESP_BUF) as *const u8, 0)
}

/// VIRTIO_SND_R_PCM_SET_PARAMS for stream 0: stereo S16 @ 44100 Hz.
unsafe fn pcm_set_params(base: u64) -> u32 {
    let rq = addr_of_mut!(REQ_BUF) as *mut u8;
    wr32(rq, 0, R_PCM_SET_PARAMS);
    wr32(rq, 4, 0); // stream_id
    wr32(rq, 8, PERIOD_BYTES * 4); // buffer_bytes (4 periods)
    wr32(rq, 12, PERIOD_BYTES); // period_bytes
    wr32(rq, 16, 0); // features
    write_volatile(rq.add(20), 2u8); // channels
    write_volatile(rq.add(21), FMT_S16);
    write_volatile(rq.add(22), RATE_44100);
    write_volatile(rq.add(23), 0u8); // padding
    ctrl_request(base, 24, 4)
}

/// A bare virtio_snd_pcm_hdr control op (PREPARE/START/STOP) for stream 0.
unsafe fn pcm_ctrl(base: u64, code: u32) -> u32 {
    let rq = addr_of_mut!(REQ_BUF) as *mut u8;
    wr32(rq, 0, code);
    wr32(rq, 4, 0); // stream_id
    ctrl_request(base, 8, 4)
}

/// Fill PCM_BUF with the next `frames` frames of a ~441 Hz square-wave tone.
unsafe fn fill_tone(frames: usize) {
    let buf = addr_of_mut!(PCM_BUF) as *mut u8;
    let half = (RATE_HZ / 441 / 2) as u32; // samples per half-cycle
    for f in 0..frames {
        let s: i16 = if (PHASE / half) & 1 == 0 { 8000 } else { -8000 };
        let b = s.to_le_bytes();
        let off = f * 4;
        write_volatile(buf.add(off), b[0]);
        write_volatile(buf.add(off + 1), b[1]);
        write_volatile(buf.add(off + 2), b[0]); // right channel = left
        write_volatile(buf.add(off + 3), b[1]);
        PHASE = PHASE.wrapping_add(1);
    }
}

// ---- 3.358 margin instrument -------------------------------------------------
// OBSERVABILITY ONLY, and COMPILED OUT of every ordinary build: the whole thing
// is behind `#[cfg(voice_trace)]`, enabled with RUSTFLAGS="--cfg voice_trace",
// so all 687 registry suites build and print exactly what they printed before.
// 3.356 saw ONE 135 ms LATE COMPLETION against a 50 ms cap; one sample cannot
// justify widening a deadline. Every boot already carries 47 SUCCESS-path
// samples of the same wait, so record min/max/max-index and report them once
// per sound_play_pcm. Nothing here touches tx_period's return value, the abort
// arm, `hz/20`, or the `[asili voice]` line.
/// The tx-queue completion deadline, in timer cycles. ONE CONSTANT, chosen at
/// 3.360 against the 3.359 DISTRIBUTION, not against a predicted contention
/// factor (3.116 killed the cost models): the traced instrument measured a max
/// SUCCESS-path wait of 42688 us and 39362 us on two boots that did NOT
/// truncate -- 85.4% and 78.7% of the old 50 ms cap -- and 3.356 caught the
/// device completing at 135 ms, 1 ms after the driver gave up. hz/5 = 200 ms
/// covers that observed completion with ~1.5x margin and the clean-boot max
/// with ~4.7x. `ctrl_request`'s own hz/20 is a DIFFERENT queue and is untouched.
#[inline(always)]
fn tx_deadline(hz: u64) -> u64 {
    (hz / 5).max(1)
}

#[cfg(voice_trace)]
static mut TXW_N: u32 = 0;
#[cfg(voice_trace)]
static mut TXW_MIN: u64 = u64::MAX;
#[cfg(voice_trace)]
static mut TXW_MAX: u64 = 0;
#[cfg(voice_trace)]
static mut TXW_MAXI: u32 = 0;

// 3.475, (B)-ingest observability ONLY: the txw_* block above measures ONE
// period's device wait. It cannot answer 3.474's pre-registered (B) question,
// which is about the WHOLE stream: how many PCM bytes per wall-clock second can
// this guest push into sound_stream_write. Same voice_trace gate, so the
// default build reads no clock and prints nothing -- all 688 green suites grade
// a byte-identical serial log.
#[cfg(voice_trace)]
static mut STRM_START: u64 = 0;
#[cfg(voice_trace)]
static mut STRM_SAMPLES: u64 = 0;

#[cfg(voice_trace)]
unsafe fn strm_reset() {
    STRM_SAMPLES = 0;
    STRM_START = crate::timer::cycles();
}
#[cfg(not(voice_trace))]
unsafe fn strm_reset() {}

#[cfg(voice_trace)]
unsafe fn strm_add(n: usize) {
    STRM_SAMPLES = STRM_SAMPLES.wrapping_add(n as u64);
}
#[cfg(not(voice_trace))]
unsafe fn strm_add(_n: usize) {}

/// Whole-stream ingest report. `bytes` counts the CALLER's mono S16 payload
/// (2 B/sample), which is the quantity a Piper-class producer would have to
/// deliver -- NOT the 4 B/frame stereo the device consumes. The comparison
/// clock is 3.474's: 22050 Hz mono 16-bit = 44100 B/s of real time.
#[cfg(voice_trace)]
unsafe fn strm_report() {
    if STRM_SAMPLES == 0 {
        return;
    }
    let hz = crate::timer::hz().max(1);
    let cyc = crate::timer::cycles().wrapping_sub(STRM_START);
    let bytes = STRM_SAMPLES.wrapping_mul(2);
    let us = cyc.wrapping_mul(1_000_000) / hz;
    // Guard the divide: a stream that measures 0 us is reported as such rather
    // than trapping, and says its own rate is unknown.
    if us == 0 {
        crate::kprintln!(
            "[virtio-sound] stream ingest: {} mono bytes in 0 us (rate UNMEASURED)",
            bytes
        );
        return;
    }
    let bps = bytes.wrapping_mul(1_000_000) / us;
    // x100 fixed point against 44100 B/s -- no float in this kernel yet (3.473).
    let xrt_x100 = bps.wrapping_mul(100) / 44100;
    crate::kprintln!(
        "[virtio-sound] stream ingest: {} mono bytes in {} us = {} B/s = {}.{:02}x realtime (44100 B/s)",
        bytes,
        us,
        bps,
        xrt_x100 / 100,
        xrt_x100 % 100
    );
}
#[cfg(not(voice_trace))]
unsafe fn strm_report() {}

#[cfg(voice_trace)]
unsafe fn txw_reset() {
    TXW_N = 0;
    TXW_MIN = u64::MAX;
    TXW_MAX = 0;
    TXW_MAXI = 0;
}
#[cfg(not(voice_trace))]
unsafe fn txw_reset() {}

/// Called on tx_period's SUCCESS exit only. Takes the start stamp (already in
/// scope) rather than an elapsed value so the default build reads no clock.
#[cfg(voice_trace)]
unsafe fn txw_record(start: u64) {
    let e = crate::timer::cycles().wrapping_sub(start);
    if e < TXW_MIN {
        TXW_MIN = e;
    }
    if e > TXW_MAX {
        TXW_MAX = e;
        TXW_MAXI = TXW_N;
    }
    TXW_N = TXW_N.wrapping_add(1);
}
#[cfg(not(voice_trace))]
unsafe fn txw_record(_start: u64) {}

#[cfg(voice_trace)]
unsafe fn txw_report() {
    if TXW_N == 0 {
        return;
    }
    let hz = crate::timer::hz().max(1);
    let us = |c: u64| c.wrapping_mul(1_000_000) / hz;
    crate::kprintln!(
        "[virtio-sound] tx wait over {} completed periods: min {} us, max {} us at period {} (cap {} us)",
        TXW_N,
        us(TXW_MIN),
        us(TXW_MAX),
        TXW_MAXI,
        us(tx_deadline(hz))
    );
}
#[cfg(not(voice_trace))]
unsafe fn txw_report() {}

/// Hand one period of PCM_BUF to the device via the tx queue; return its status.
unsafe fn tx_period(base: u64, len: u32) -> u32 {
    wr32(addr_of_mut!(XFER_HDR) as *mut u8, 0, 0); // stream_id 0
    let dt = addr_of_mut!(TX_DESC) as *mut Desc;
    write_volatile(dt.add(0), Desc { addr: addr_of_mut!(XFER_HDR) as u64, len: 4, flags: F_NEXT, next: 1 });
    write_volatile(dt.add(1), Desc { addr: addr_of_mut!(PCM_BUF) as u64, len, flags: F_NEXT, next: 2 });
    write_volatile(dt.add(2), Desc { addr: addr_of_mut!(TX_STATUS) as u64, len: 8, flags: F_WRITE, next: 0 });
    let avail = addr_of_mut!(TX_AVAIL);
    let idx = read_volatile(addr_of!((*avail).idx));
    let ring0 = addr_of_mut!((*avail).ring) as *mut u16;
    write_volatile(ring0.add((idx as usize) % QSZ), 0u16);
    dsb();
    write_volatile(addr_of_mut!((*avail).idx), idx.wrapping_add(1));
    dsb();
    let prev = used_idx(addr_of!(TX_USED.idx));
    w(base, R_QUEUE_NOTIFY, 2);
    // Bound to real time (see `tx_deadline`): a stalled tx queue must not hang
    // the shell.
    let start = crate::timer::cycles();
    let hz = crate::timer::hz().max(1);
    let deadline = tx_deadline(hz);
    while used_idx(addr_of!(TX_USED.idx)) == prev {
        if crate::timer::cycles().wrapping_sub(start) > deadline {
            // OBSERVABILITY ONLY (3.347) -- the return value and the abort are
            // UNCHANGED. Reporting the elapsed time AT this arm is tautological:
            // the loop above exits the instant elapsed passes `deadline`, so it
            // can only ever read ~50 ms whether the deadline is the binding
            // constraint or the device is wedged. What DOES discriminate is
            // whether the device ever completes this descriptor at all, so keep
            // watching for a bounded post-mortem window and say which happened.
            let t_out = crate::timer::cycles().wrapping_sub(start);
            // ~1 s total, stated ABSOLUTELY. It used to read `deadline * 20`,
            // which at the old hz/20 was EXACTLY `hz`; writing it as `hz` keeps
            // the wedged-device post-mortem byte-identical to what it was and
            // stops it stretching to 5 s just because the deadline widened.
            let pm = hz;
            let mut landed: u64 = 0;
            while crate::timer::cycles().wrapping_sub(start) < pm {
                if used_idx(addr_of!(TX_USED.idx)) != prev {
                    landed = crate::timer::cycles().wrapping_sub(start);
                    break;
                }
                core::hint::spin_loop();
            }
            let ms = |c: u64| c.wrapping_mul(1000) / hz;
            if landed != 0 {
                crate::kprintln!(
                    "[virtio-sound] tx queue timeout at {} ms (cap {} ms) -- LATE COMPLETION at {} ms: device alive, deadline is the binding constraint",
                    ms(t_out), ms(deadline), ms(landed));
            } else {
                crate::kprintln!(
                    "[virtio-sound] tx queue timeout at {} ms (cap {} ms) -- NO completion within {} ms: device wedged, deadline innocent",
                    ms(t_out), ms(deadline), ms(pm));
            }
            return 0;
        }
        core::hint::spin_loop();
    }
    txw_record(start);
    rd32(addr_of_mut!(TX_STATUS) as *const u8, 0)
}

/// Play a short test tone through the virtio-sound device — the end-to-end proof
/// that the audio path works (captured by QEMU's `wav` audiodev). Returns false
/// if no device is present or PCM setup was rejected. This is the real signal
/// under Asili Voice until neural TTS (Piper) lands; `speak()` calls it.
pub fn sound_play_tone() -> bool {
    if !sound_present() {
        return false;
    }
    let base = sound_base();
    // SAFETY: exclusive kernel-context access to the device + our vrings.
    unsafe {
        if !ensure_started(base) {
            return false;
        }
        let mut sent = 0u32;
        for _ in 0..16 {
            fill_tone(PERIOD_BYTES as usize / 4);
            if tx_period(base, PERIOD_BYTES) != SND_S_OK {
                break;
            }
            sent += 1;
        }
        crate::kprintln!(
            "[virtio-sound] streamed {} periods (~{} ms) of a 441 Hz tone",
            sent,
            sent * (PERIOD_BYTES / 4) * 1000 / RATE_HZ
        );
        sent > 0
    }
}

/// Stream a mono PCM buffer (signed 16-bit samples) to the sound device,
/// duplicated to both channels. Starts/configures the stream on first use.
/// This is the general playback entry point the Asili Voice synthesizer uses.
pub fn sound_play_pcm(samples: &[i16]) -> bool {
    // One code path: the whole-buffer form is the streaming form with a single
    // write between begin and end (design-3.367 (B), 3.370).
    sound_stream_begin() && sound_stream_write(samples) && sound_stream_end()
}

/// Hand the staged (possibly partial) period to the device. Returns false and
/// names the abort on a non-OK status; the staging buffer is emptied either way.
unsafe fn submit_staged(base: u64) -> bool {
    if PCM_FILL == 0 {
        return true;
    }
    let bytes = (PCM_FILL as u32) * 4;
    PCM_FILL = 0;
    let st = tx_period(base, bytes);
    if st != SND_S_OK {
        // 3.343: this was the ONLY early exit in the submit loop and it was
        // SILENT (say()'s bool is discarded by its callers), so a guest-side
        // abort and a host-side wav truncation are observationally identical.
        // Name it. Prints ONLY on the failing path -- the passing case is
        // byte-identical on serial, so the [asili voice] line all 687 green
        // suites grade is untouched. 3.370: the total period count is no longer
        // knowable in advance (the stream has no end until the caller says so),
        // so the "of N" half is gone -- the index and the bytes already
        // submitted, which is what 3.344 actually read, are both kept.
        crate::kprintln!(
            "[voice] tx_period ABORT at period {} (status {:#x}, {} PCM bytes submitted)",
            PCM_PERIODS,
            st,
            PCM_PERIODS * PERIOD_BYTES as usize
        );
        return false;
    }
    PCM_PERIODS += 1;
    true
}

/// Open a streaming playback session: configure/start the stream once and reset
/// the staging buffer. Pair with [`sound_stream_write`] + [`sound_stream_end`].
pub fn sound_stream_begin() -> bool {
    if !sound_present() {
        return false;
    }
    let base = sound_base();
    // SAFETY: exclusive kernel-context access to the device + our vrings.
    unsafe {
        if !ensure_started(base) {
            return false;
        }
        txw_reset();
        strm_reset();
        PCM_FILL = 0;
        PCM_PERIODS = 0;
        true
    }
}

/// Push mono samples into the open stream, duplicated to both channels. Chunks
/// of ANY length are accepted -- whole periods go to the device as they fill and
/// the remainder is carried in PCM_BUF until the next write or the end of the
/// stream, so the caller never has to know the device's period size.
pub fn sound_stream_write(samples: &[i16]) -> bool {
    if !sound_present() {
        return false;
    }
    let base = sound_base();
    // SAFETY: exclusive kernel-context access to the device + our vrings.
    unsafe {
        let frames_per_period = (PERIOD_BYTES / 4) as usize; // stereo S16
        let buf = addr_of_mut!(PCM_BUF) as *mut u8;
        let mut i = 0usize;
        while i < samples.len() {
            let take = core::cmp::min(frames_per_period - PCM_FILL, samples.len() - i);
            for f in 0..take {
                let s = samples[i + f];
                let b = s.to_le_bytes();
                let off = (PCM_FILL + f) * 4;
                write_volatile(buf.add(off), b[0]);
                write_volatile(buf.add(off + 1), b[1]);
                write_volatile(buf.add(off + 2), b[0]);
                write_volatile(buf.add(off + 3), b[1]);
            }
            PCM_FILL += take;
            i += take;
            if PCM_FILL == frames_per_period && !submit_staged(base) {
                return false;
            }
        }
        strm_add(samples.len());
        true
    }
}

/// Close the stream: flush whatever partial period is staged and report the tx
/// wait distribution for the whole session.
pub fn sound_stream_end() -> bool {
    if !sound_present() {
        return false;
    }
    let base = sound_base();
    // SAFETY: exclusive kernel-context access to the device + our vrings.
    unsafe {
        let ok = submit_staged(base);
        txw_report();
        strm_report();
        ok
    }
}

/// One-time queue setup + PCM stream configuration (SET_PARAMS/PREPARE/START).
/// Returns true once the stream is live and ready to accept tx buffers.
unsafe fn ensure_started(base: u64) -> bool {
    if STARTED {
        return true;
    }
    queue_setup(
        base,
        0,
        addr_of_mut!(CTRL_DESC) as u64,
        addr_of_mut!(CTRL_AVAIL) as u64,
        addr_of_mut!(CTRL_USED) as u64,
    );
    queue_setup(
        base,
        2,
        addr_of_mut!(TX_DESC) as u64,
        addr_of_mut!(TX_AVAIL) as u64,
        addr_of_mut!(TX_USED) as u64,
    );
    let st = r(base, R_STATUS) | S_DRIVER_OK;
    w(base, R_STATUS, st); // device is now live
    let a = pcm_set_params(base);
    let b = pcm_ctrl(base, R_PCM_PREPARE);
    let c = pcm_ctrl(base, R_PCM_START);
    crate::kprintln!("[virtio-sound] set_params={:#x} prepare={:#x} start={:#x}", a, b, c);
    if a != SND_S_OK || b != SND_S_OK || c != SND_S_OK {
        crate::kprintln!("[virtio-sound] PCM setup rejected");
        return false;
    }
    STARTED = true;
    true
}

// ===========================================================================
// virtio-net (device id 1): a minimal L2 driver reusing the split-virtqueue
// machinery above. Sets up the RX (queue 0) and TX (queue 1) rings, reads the
// MAC from config space, and can send an ARP request + receive the reply — proof
// that both directions work end to end. IP/UDP/TCP are later milestones.
// ===========================================================================

const NBUF: usize = QSZ; // RX buffers (one per descriptor)
const VNET_HDR: usize = 12; // virtio_net_hdr (v1) prepended to every packet

static mut NET_BASE: u64 = 0;
static mut NET_MAC: [u8; 6] = [0; 6];
static mut GW_MAC: [u8; 6] = [0; 6]; // gateway MAC, learned via ARP
static mut GW_KNOWN: bool = false;
static mut RX_COUNT: u32 = 0;
/// Frames taken OFF the RX used ring, counted before parse or any filter.
/// `RX_COUNT` is a MATCHED-segment counter (3.516 honest limit); this one is the
/// raw absorption tally, so "absorbed" and "matched for me" stop being one number.
static mut RX_RAW_COUNT: u32 = 0;
/// The SINK loop's two escapes, NAMED (3.521). 3.520 finding (1): `net_tcp_sink`
/// is the pair whose raw→matched span has exactly TWO exits — (A) `parse_tcp`
/// returned `None`, (B) the 4-tuple did not match — so a frame absorbed but not
/// matched there is one of these two and nothing else. HONEST LIMIT: only that
/// one loop increments them; four other raw/matched pairs in this file skip by
/// ENCLOSING `if` rather than `continue` and stay uninstrumented, so
/// `unparsed + offtuple == raw - matched` is an identity over the SINK WINDOW,
/// never over a whole boot. ARP, malformed and short frames are NOT separable
/// here: all three collapse into `parse_tcp`'s single `None` (3.520), which is
/// why this buys a TWO-way split and not the four 3.518 pre-registered.
static mut RX_UNPARSED: u32 = 0;
static mut RX_OFFTUPLE: u32 = 0;
/// The OTHER TWO raw sites inside the sink window, named (3.522 pre-registration).
/// `net_tcp_sink` takes its cursor BEFORE `tcp_accept` ("the ARP is the peer's cue
/// to dial", :3140), so `tcp_accept` and `tcp_close_cur` each dequeue off the SAME
/// ring inside the window the census covers — and each has raw-without-matched
/// escapes that no counter modelled, which is the shape of 3.518/3.521's delta of
/// one. These five are observability ONLY: no `continue` was removed and no filter
/// loosened. With `esc` = the sum of ALL SEVEN escape counters, the pre-committed
/// reading is `esc == raw - matched` (the frame is NAMED) vs `esc < raw - matched`
/// (a frame still escapes every modelled branch).
static mut RX_ACC_UNPARSED: u32 = 0;
static mut RX_ACC_OFFPORT: u32 = 0;
static mut RX_ACC_OFFCONN: u32 = 0;
static mut RX_CLO_UNPARSED: u32 = 0;
static mut RX_CLO_OFFTUPLE: u32 = 0;

/// Number of times a descriptor was OFFERED BACK to the device — the census's
/// missing term `R`, design-3.535 §4 (instrument (B)).
///
/// Why a count and not a cursor: `NET_RX_AVAIL.idx` has exactly two writers,
/// `net_setup`'s one-shot `= NBUF` and `net_rx_recycle`'s `+1`, so `avail` is
/// the identity `NBUF + R`. A used-ring CURSOR would answer a different
/// question — how far the driver has REACHED — and under a double walk of the
/// same element it advances ONCE where `R` advances TWICE, i.e. it reads the
/// suspected defect as absent (design-3.535 §3). The quantity that decides
/// branch (iii) is `R`, so `R` is what is counted.
static mut RX_RECYCLED: u32 = 0;

/// The used-ring high-water mark a NESTED consumer has already taken AND already
/// recycled (design-3.529 §3, candidate (a)).
///
/// `net_arp_probe` consumes one used-ring element itself and drops an `RxSlot`
/// over it, so that element is recycled before the probe returns. A walker whose
/// cursor was sampled BEFORE the ARP (which every listener's must be — 2.759:
/// the ARP is the peer's cue to dial, so a cursor read after it starts past the
/// SYN it provoked) then walks that same element a second time, builds a second
/// `RxSlot` on the same `elem.id`, and recycles it AGAIN. 3.536 MEASURED that
/// second publish: `R == U + 1` on a first-command sink run.
///
/// So the consumer publishes what it consumed through, and the walkers skip
/// exactly that — not by moving `cur0` later (which would give back the SYN this
/// stack spent 2.759 learning to catch), but by stepping over the slots someone
/// else has already accounted for. A frame nobody consumed still reaches the
/// loop.
///
/// 0 is not a sentinel: it is a legitimate index, so a mark is only ever acted
/// on through the wrapping comparison in `rx_skip_consumed`.
static mut RX_CONSUMED_IDX: u16 = 0;

/// Advance a walker's cursor to `RX_CONSUMED_IDX` when — and only when — the
/// mark is genuinely AHEAD of it.
///
/// The comparison is `wrapping_sub(..) as i16 > 0`, not `>`. These are virtio
/// ring indices: they are free-running `u16` that wrap at 65536, so a plain `>`
/// reads a mark of 3 as BEHIND a cursor of 65534 when it is 5 slots ahead, and
/// the skip silently stops happening after the first wrap. Named in
/// design-3.529 §3 so this tick could not get it quietly wrong.
unsafe fn rx_skip_consumed(cur: u16) -> u16 {
    let mark = read_volatile(addr_of!(RX_CONSUMED_IDX));
    if mark.wrapping_sub(cur) as i16 > 0 { mark } else { cur }
}

/// Standard 16-bit ones-complement internet checksum (RFC 1071).
/// Fold one buffer into a running ones-complement (RFC 1071) sum, so a checksum
/// may span a pseudo-header, a segment header and a payload without first
/// copying the three into one contiguous scratch. Every buffer but the LAST must
/// have an EVEN length: an odd tail is zero-padded, and padding is only correct
/// at the very end of the summed data.
fn inet_sum_add(mut sum: u32, data: &[u8]) -> u32 {
    let mut i = 0;
    while i + 1 < data.len() {
        sum += ((data[i] as u32) << 8) | (data[i + 1] as u32);
        i += 2;
    }
    if i < data.len() {
        sum += (data[i] as u32) << 8;
    }
    sum
}

/// Carry-fold a running sum into 16 bits and complement it into the wire value.
fn inet_sum_fold(mut sum: u32) -> u16 {
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

fn inet_checksum(data: &[u8]) -> u16 {
    inet_sum_fold(inet_sum_add(0, data))
}

static mut NET_RX_DESC: DescTable = DescTable { d: [DESC0; QSZ] };
static mut NET_RX_AVAIL: AvailRing = AvailRing { flags: 0, idx: 0, ring: [0; QSZ] };
static mut NET_RX_USED: UsedRing = UsedRing { flags: 0, idx: 0, ring: [UsedElem { id: 0, len: 0 }; QSZ] };
static mut NET_TX_DESC: DescTable = DescTable { d: [DESC0; QSZ] };
static mut NET_TX_AVAIL: AvailRing = AvailRing { flags: 0, idx: 0, ring: [0; QSZ] };
static mut NET_TX_USED: UsedRing = UsedRing { flags: 0, idx: 0, ring: [UsedElem { id: 0, len: 0 }; QSZ] };
static mut RX_BUFS: [[u8; 2048]; NBUF] = [[0; 2048]; NBUF];
static mut TX_BUF: [u8; 2048] = [0; 2048];

/// Bring up the virtio-net device: negotiate, read MAC, arm RX, ready TX.
fn net_setup(base: u64) -> bool {
    // SAFETY: MMIO on a detected virtio-net device; single-threaded bring-up.
    unsafe {
        w(base, R_STATUS, 0);
        let mut st = S_ACK;
        w(base, R_STATUS, st);
        st |= S_DRIVER;
        w(base, R_STATUS, st);

        // Accept VIRTIO_NET_F_MAC (bit 5) and VIRTIO_F_VERSION_1 (bit 32).
        w(base, R_DEVICE_FEATURES_SEL, 0);
        let flo = r(base, R_DEVICE_FEATURES);
        w(base, R_DRIVER_FEATURES_SEL, 0);
        w(base, R_DRIVER_FEATURES, flo & (1 << 5));
        w(base, R_DRIVER_FEATURES_SEL, 1);
        w(base, R_DRIVER_FEATURES, 1);
        st |= S_FEATURES_OK;
        w(base, R_STATUS, st);
        if r(base, R_STATUS) & S_FEATURES_OK == 0 {
            crate::kprintln!("[virtio-net] FEATURES_OK rejected");
            w(base, R_STATUS, S_FAILED);
            return false;
        }

        for i in 0..6 {
            NET_MAC[i] = read_volatile((base + R_CONFIG + i as u64) as *const u8);
        }

        // RX queue 0: point at our ring, then fill every descriptor with a
        // device-writable buffer and publish them all.
        queue_setup(
            base,
            0,
            addr_of_mut!(NET_RX_DESC) as u64,
            addr_of_mut!(NET_RX_AVAIL) as u64,
            addr_of_mut!(NET_RX_USED) as u64,
        );
        let rxd = addr_of_mut!(NET_RX_DESC) as *mut Desc;
        let rring = addr_of_mut!(NET_RX_AVAIL.ring) as *mut u16;
        for i in 0..NBUF {
            write_volatile(
                rxd.add(i),
                Desc { addr: addr_of_mut!(RX_BUFS[i]) as u64, len: 2048, flags: F_WRITE, next: 0 },
            );
            write_volatile(rring.add(i), i as u16);
        }
        dsb();
        write_volatile(addr_of_mut!(NET_RX_AVAIL.idx), NBUF as u16);
        dsb();

        // TX queue 1: ring only (buffers are supplied per send).
        queue_setup(
            base,
            1,
            addr_of_mut!(NET_TX_DESC) as u64,
            addr_of_mut!(NET_TX_AVAIL) as u64,
            addr_of_mut!(NET_TX_USED) as u64,
        );

        st |= S_DRIVER_OK;
        w(base, R_STATUS, st);
        w(base, R_QUEUE_NOTIFY, 0); // tell the device RX buffers are ready

        NET_BASE = base;
        crate::kprintln!(
            "[virtio-net] up @ {:#010x}, MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, {} rx buffers",
            base, NET_MAC[0], NET_MAC[1], NET_MAC[2], NET_MAC[3], NET_MAC[4], NET_MAC[5], NBUF
        );
        true
    }
}

pub fn net_present() -> bool {
    // SAFETY: scalar read.
    unsafe { NET_BASE != 0 }
}
pub fn net_mac() -> [u8; 6] {
    // SAFETY: written once at setup.
    unsafe { NET_MAC }
}

/// Update the active MAC when switching to late-attached Wi-Fi and clear stale IP/gateway state.
#[cfg(feature = "pc")]
pub fn set_net_mac(mac: [u8; 6]) {
    // SAFETY: called during late Wi-Fi attachment before DHCP runs.
    unsafe {
        NET_MAC = mac;
        DHCP_HAVE = false;
        DHCP_IP = [0; 4];
        DHCP_MASK = [0; 4];
        DHCP_GW = [0; 4];
        DHCP_DNS = [0; 4];
        DHCP_SRV = [0; 4];
        DHCP_SERVER_MAC = [0; 6];
        ARP_CACHE = [([0; 4], [0; 6]); 4];
        ARP_CACHE_NEXT = 0;
        GW_KNOWN = false;
        write_volatile(addr_of_mut!(NET_ROUTE), None);
    }
}
pub fn net_rx_count() -> u32 {
    // SAFETY: scalar read.
    unsafe { RX_COUNT }
}
pub fn net_rx_raw_count() -> u32 {
    // SAFETY: scalar read.
    unsafe { RX_RAW_COUNT }
}
pub fn net_rx_unparsed() -> u32 {
    // SAFETY: scalar read.
    unsafe { RX_UNPARSED }
}
pub fn net_rx_offtuple() -> u32 {
    // SAFETY: scalar read.
    unsafe { RX_OFFTUPLE }
}
/// The 3.522 sites: `tcp_accept`'s three raw-without-matched escapes and
/// `tcp_close_cur`'s two. SAFETY on each: scalar read.
pub fn net_rx_acc_unparsed() -> u32 { unsafe { RX_ACC_UNPARSED } }
pub fn net_rx_acc_offport() -> u32 { unsafe { RX_ACC_OFFPORT } }
pub fn net_rx_acc_offconn() -> u32 { unsafe { RX_ACC_OFFCONN } }
pub fn net_rx_clo_unparsed() -> u32 { unsafe { RX_CLO_UNPARSED } }
pub fn net_rx_clo_offtuple() -> u32 { unsafe { RX_CLO_OFFTUPLE } }

/// The RX ring's two published indices, for design-3.529 §4.2 — the arm that
/// decides whether the double-walk is a COUNTER defect or a real DOUBLE
/// RECYCLE. `avail.idx` counts every buffer this driver has offered the device
/// (it starts at `NBUF`, `:949`); `used.idx` counts every frame the device has
/// handed back. Each delivered frame that is consumed exactly once costs one
/// recycle, so `avail - used` can never EXCEED `NBUF`; a value above it is a
/// buffer published twice. Observability only: nothing here is written, and
/// `net_rx_recycle` is unchanged.
///
/// SAFETY on both: volatile scalar read of a driver-owned ring header.
pub fn net_rx_avail_idx() -> u16 { unsafe { read_volatile(addr_of!(NET_RX_AVAIL.idx)) } }
pub fn net_rx_used_idx() -> u16 { unsafe { used_idx(addr_of!(NET_RX_USED.idx)) } }

/// ONE-PLACE SNAPSHOT of the pair, with `used` read FIRST (finding 3.531's
/// pre-registered step). The census used to take these as two separate reads
/// inside one `kprintln!` argument list. `avail` is written only by the DRIVER
/// (this core, and not during the census), but `used` is written by the DEVICE
/// at any instant -- so a frame handed back BETWEEN the two reads raised `used`
/// alone and made `avail - used` read one LOW. Reading `used` FIRST cannot make
/// that error in the same direction: a hand-back landing between the reads now
/// leaves the older, lower `used` beside the same `avail`, so the pair errs
/// HIGH. The sign of any remaining race is therefore REVERSED, which is exactly
/// what 3.531 pre-committed to reading.
///
/// Observability only: nothing is written here, no counter, cursor or
/// `net_rx_recycle` path changes, and the caller's printed line is unchanged.
///
/// 3.535 step (instrument (B)): a THIRD value, `RX_RECYCLED` = the number of
/// completed `net_rx_recycle` calls (`R`). Unlike `used`, this one cannot skew
/// against `avail`: BOTH are written only by the driver, on this core, and the
/// census is itself driver code — so no recycle can land between the two reads
/// and `avail - NBUF == R` is a claim about the code, not about timing. The two
/// existing fields and their read order are UNCHANGED.
pub fn net_rx_ring_snapshot() -> (u16, u16, u32) {
    let used = net_rx_used_idx();
    let avail = net_rx_avail_idx();
    // SAFETY: single-core kernel context; a plain read of our own counter.
    let recycled = unsafe { read_volatile(addr_of!(RX_RECYCLED)) };
    (avail, used, recycled)
}

#[cfg(feature = "pc")]
pub fn net_rx_ring_ok() -> bool {
    let (avail, used, recycled) = net_rx_ring_snapshot();
    avail.wrapping_sub(used) <= NBUF as u16 && avail.wrapping_sub(NBUF as u16) == recycled as u16
}

/// Offer RX descriptor `id` back to the device.
///
/// The avail ring is the driver's half of the contract: a descriptor the device
/// has filled and handed back in the USED ring is ours until we re-publish it,
/// and until we do, it is one fewer place an inbound frame can land. The
/// descriptor table entry is rewritten rather than assumed — the buffer address,
/// the full 2048-byte length and F_WRITE are what make it usable again, and a
/// device that wrote a short frame does not restore the length we advertised.
unsafe fn net_rx_recycle(id: u32) {
    if NET_BASE == 0 {
        return;
    }
    // An id outside the pool is not ours to hand back (device input; never wrapped onto another buffer).
    if id as usize >= NBUF {
        return;
    }
    let i = id as usize;
    let rxd = addr_of_mut!(NET_RX_DESC) as *mut Desc;
    write_volatile(
        rxd.add(i),
        Desc { addr: addr_of_mut!(RX_BUFS[i]) as u64, len: 2048, flags: F_WRITE, next: 0 },
    );
    let idx = read_volatile(addr_of!(NET_RX_AVAIL.idx));
    let ring = addr_of_mut!(NET_RX_AVAIL.ring) as *mut u16;
    write_volatile(ring.add((idx as usize) % QSZ), i as u16);
    dsb();
    write_volatile(addr_of_mut!(NET_RX_AVAIL.idx), idx.wrapping_add(1));
    dsb();
    w(NET_BASE, R_QUEUE_NOTIFY, 0);
    // design-3.535 §4: count the publish, not the entry. Deliberately AFTER the
    // `NET_BASE == 0` early return above — a suppressed recycle raises no
    // `avail` and must not be counted as one, or the identity it is here to
    // test would be broken by the instrument itself.
    RX_RECYCLED = RX_RECYCLED.wrapping_add(1);
}

/// A received RX descriptor, held for exactly as long as the frame in its buffer
/// is being read and returned to the device when it goes out of scope.
///
/// Why a guard and not a call at the end of each loop: the RX ring is a fixed
/// pool of `NBUF` buffers, and `net_setup` published all of them once. Nothing
/// ever gave one back, so a boot had a LIFETIME budget of `NBUF` inbound frames
/// — measured, not feared: ten pings in one boot answered five, the driver's
/// `rx frames` counter froze at 8, and the NIC stayed deaf until reboot. The
/// device was fine; we had simply stopped offering it anywhere to put the next
/// frame. (The same shape as 2.749's UART deafness.)
///
/// Recycling must happen on EVERY path out of a frame, exactly once: twice
/// publishes one buffer into two ring slots, and never publishing is the bug
/// above. These loops leave a frame by `continue` from several places and by
/// `return` from several more, so "exactly once, on every path" is not a rule to
/// audit by eye — it is precisely what scope exit means, which is what `Drop`
/// is. The guard is created straight after the used-ring element is read and
/// lives to the end of that frame's block, so the buffer is also still off the
/// device's free list while it is being parsed.
struct RxSlot(u32);

impl Drop for RxSlot {
    fn drop(&mut self) {
        // SAFETY: the id came out of a used-ring element, so it indexes our own
        // descriptor table, and the frame that occupied it is finished with.
        unsafe { net_rx_recycle(self.0) }
    }
}

/// Send an ARP request for the SLIRP gateway (10.0.2.2) and wait for the reply —
/// proves TX and RX both work. Returns true if a frame was received.
pub fn net_arp_probe() -> bool {
    if !net_present() {
        return false;
    }
    // SAFETY: exclusive kernel-context access to the device + our rings/buffers.
    unsafe {
        let base = NET_BASE;
        // Capture the RX used index BEFORE sending — the reply can arrive almost
        // instantly, so baselining after the send would miss it.
        let base_rx = used_idx(addr_of!(NET_RX_USED.idx));
        let tx = addr_of_mut!(TX_BUF) as *mut u8;
        for i in 0..VNET_HDR {
            *tx.add(i) = 0; // zero virtio_net_hdr
        }
        let f = tx.add(VNET_HDR); // ethernet frame
        for i in 0..6 {
            *f.add(i) = 0xff; // dest: broadcast
            *f.add(6 + i) = NET_MAC[i]; // src: us
        }
        *f.add(12) = 0x08;
        *f.add(13) = 0x06; // ethertype ARP
        let arp: [u8; 28] = [
            0x00, 0x01, 0x08, 0x00, 6, 4, 0x00, 0x01, // htype/ptype/hlen/plen/op=request
            NET_MAC[0], NET_MAC[1], NET_MAC[2], NET_MAC[3], NET_MAC[4], NET_MAC[5], // sender MAC
            10, 0, 2, 15, // sender IP 10.0.2.15
            0, 0, 0, 0, 0, 0, // target MAC (unknown)
            10, 0, 2, 2, // target IP 10.0.2.2 (gateway)
        ];
        for (i, &b) in arp.iter().enumerate() {
            *f.add(14 + i) = b;
        }
        let total = (VNET_HDR + 14 + 28) as u32;

        let txd = addr_of_mut!(NET_TX_DESC) as *mut Desc;
        write_volatile(txd.add(0), Desc { addr: addr_of_mut!(TX_BUF) as u64, len: total, flags: 0, next: 0 });
        let tidx = read_volatile(addr_of!(NET_TX_AVAIL.idx));
        let tring = addr_of_mut!(NET_TX_AVAIL.ring) as *mut u16;
        write_volatile(tring.add((tidx as usize) % QSZ), 0);
        dsb();
        write_volatile(addr_of_mut!(NET_TX_AVAIL.idx), tidx.wrapping_add(1));
        dsb();
        w(base, R_QUEUE_NOTIFY, 1);
        crate::kprintln!("[virtio-net] sent ARP who-has 10.0.2.2");

        // Wait for a NEW frame (rx used index advances past the baseline).
        let mut wait = Wait::new(ARP_WAIT_MS);
        loop {
            if used_idx(addr_of!(NET_RX_USED.idx)) != base_rx {
                let uring = addr_of!(NET_RX_USED.ring) as *const UsedElem;
                let elem = read_volatile(uring.add((base_rx as usize) % QSZ));
                RX_RAW_COUNT += 1;
                let _slot = RxSlot(elem.id);
                // design-3.529 §3(a): publish the high-water mark this consumer
                // took, so a walker holding a cursor sampled before this ARP does
                // not walk — and re-recycle — the element we are about to drop an
                // `RxSlot` over. Written where the element is TAKEN, not where the
                // function returns: the recycle is the `RxSlot` drop below, and a
                // mark written after an early `return` path would be missed.
                write_volatile(addr_of_mut!(RX_CONSUMED_IDX), base_rx.wrapping_add(1));
                let frame = rx_bytes(&elem);
                let et = crate::netparse::ethertype(frame).unwrap_or(0);
                let b = |i: usize| frame.get(i).copied().unwrap_or(0);
                RX_COUNT += 1;
                crate::kprintln!(
                    "[virtio-net] RX {} bytes, ethertype {:#06x}, src {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                    frame.len(), et,
                    b(6), b(7), b(8), b(9), b(10), b(11)
                );
                if let Some(mac) = crate::netparse::arp_sender_mac(frame) {
                    // Learn the gateway MAC from the ARP reply's sender field
                    // (Ethernet 14 + ARP sender-hardware-address offset 8 = 22).
                    GW_MAC = mac;
                    GW_KNOWN = true;
                    crate::kprintln!("[virtio-net] -> ARP reply received (TX + RX round-trip OK)");
                } else {
                    #[cfg(feature = "pc")]
                    if !GW_KNOWN && DHCP_GW != [0; 4] && DHCP_SERVER_MAC != [0; 6] {
                        GW_MAC = DHCP_SERVER_MAC;
                        GW_KNOWN = true;
                        arp_cache_put(DHCP_GW, DHCP_SERVER_MAC);
                    }
                }
                return true;
            }
            if wait.turns() & 0xFF == 0 && net_abort() {
                return false;
            }
            if wait.over() {
                crate::kprintln!("[virtio-net] no reply within timeout (no ARP answer in {} s)", ARP_WAIT_MS / 1000);
                #[cfg(feature = "pc")]
                if !GW_KNOWN && DHCP_GW != [0; 4] && DHCP_SERVER_MAC != [0; 6] {
                    GW_MAC = DHCP_SERVER_MAC;
                    GW_KNOWN = true;
                    arp_cache_put(DHCP_GW, DHCP_SERVER_MAC);
                    return true;
                }
                return false;
            }
        }
    }
}

/// Ping the SLIRP gateway (10.0.2.2) with an ICMP echo request over IPv4 and wait
/// for the echo reply. Learns the gateway MAC via ARP first if needed. This is raw
/// ICMP over a hardcoded SLIRP config, not a general IP stack (no ARP cache/DHCP/
/// routing yet) — see docs/07.
pub fn net_ping() -> bool {
    #[cfg(feature = "pc")]
    if crate::afrivpn::killswitch_blocks_egress([10, 0, 2, 2], false, false) {
        return false;
    }
    if !net_present() {
        return false;
    }
    // SAFETY: exclusive kernel-context access to the device + rings/buffers.
    unsafe {
        if !GW_KNOWN {
            net_arp_probe(); // learn the gateway MAC
        }
        if !GW_KNOWN {
            crate::kprintln!("[net] ping: could not resolve the gateway MAC");
            return false;
        }
        let base = NET_BASE;

        // ICMP echo request (8 bytes): type 8, code 0, checksum, id, seq.
        let mut icmp = [0u8; 8];
        icmp[0] = 8;
        icmp[4] = 0x13;
        icmp[5] = 0x37;
        icmp[7] = 0x01;
        let ck = inet_checksum(&icmp);
        icmp[2] = (ck >> 8) as u8;
        icmp[3] = ck as u8;

        // IPv4 header (20 bytes).
        let mut ip = [0u8; 20];
        ip[0] = 0x45; // version 4, IHL 5
        let total: u16 = 20 + 8;
        ip[2] = (total >> 8) as u8;
        ip[3] = total as u8;
        ip[8] = 64; // TTL
        ip[9] = 1; // protocol ICMP
        ip[12] = 10; ip[13] = 0; ip[14] = 2; ip[15] = 15; // src 10.0.2.15
        ip[16] = 10; ip[17] = 0; ip[18] = 2; ip[19] = 2; // dst 10.0.2.2
        let ipck = inet_checksum(&ip);
        ip[10] = (ipck >> 8) as u8;
        ip[11] = ipck as u8;

        // Assemble Ethernet + IPv4 + ICMP into TX_BUF (after the virtio_net_hdr).
        let tx = addr_of_mut!(TX_BUF) as *mut u8;
        for i in 0..VNET_HDR {
            *tx.add(i) = 0;
        }
        let f = tx.add(VNET_HDR);
        for i in 0..6 {
            *f.add(i) = GW_MAC[i];
            *f.add(6 + i) = NET_MAC[i];
        }
        *f.add(12) = 0x08;
        *f.add(13) = 0x00; // ethertype IPv4
        for i in 0..20 {
            *f.add(14 + i) = ip[i];
        }
        for i in 0..8 {
            *f.add(34 + i) = icmp[i];
        }
        let frame_len = 14 + 20 + 8;

        let base_rx = used_idx(addr_of!(NET_RX_USED.idx)); // baseline before send
        let txd = addr_of_mut!(NET_TX_DESC) as *mut Desc;
        write_volatile(
            txd.add(0),
            Desc { addr: addr_of_mut!(TX_BUF) as u64, len: (VNET_HDR + frame_len) as u32, flags: 0, next: 0 },
        );
        let tidx = read_volatile(addr_of!(NET_TX_AVAIL.idx));
        let tring = addr_of_mut!(NET_TX_AVAIL.ring) as *mut u16;
        write_volatile(tring.add((tidx as usize) % QSZ), 0);
        dsb();
        write_volatile(addr_of_mut!(NET_TX_AVAIL.idx), tidx.wrapping_add(1));
        dsb();
        w(base, R_QUEUE_NOTIFY, 1);
        crate::kprintln!("[net] ping 10.0.2.2 (ICMP echo request sent)");

        // Consume RX frames until we see the ICMP echo reply or time out.
        let mut cur = base_rx;
        let mut wait = Wait::new(PING_WAIT_MS);
        loop {
            if used_idx(addr_of!(NET_RX_USED.idx)) != cur {
                let uring = addr_of!(NET_RX_USED.ring) as *const UsedElem;
                let elem = read_volatile(uring.add((cur as usize) % QSZ));
                cur = cur.wrapping_add(1);
                RX_RAW_COUNT += 1;
                let _slot = RxSlot(elem.id);
                if crate::netparse::icmp_type(rx_bytes(&elem)) == Some(0) {
                    RX_COUNT += 1;
                    crate::kprintln!("[net] ICMP echo reply from 10.0.2.2 (ping OK)");
                    return true;
                }
            }
            if wait.turns() & 0xFF == 0 && net_abort() {
                return false;
            }
            if wait.over() {
                crate::kprintln!("[net] ping: no echo reply within timeout (no answer in {} s)", PING_WAIT_MS / 1000);
                return false;
            }
        }
    }
}

/// What one DNS query came back with.
///
/// THREE states, not a `bool` and not an `Option`, because the two non-answers
/// are different things and a green suite depends on the difference: a response
/// carrying only CNAMEs still completed a UDP round trip, and `net-test.sh:35`
/// greps the "UDP round-trip OK" line that says so. Folding "the resolver
/// answered, with no address" into "the resolver did not answer" would turn a
/// permissive stack into a red suite (design-2.767 §2(c)).
enum DnsOutcome {
    /// Nothing came back within the timeout (or the rig could not send).
    NoResponse,
    /// A response with >= 1 answer arrived; `Some(ip)` if one answer was an A.
    Answered(Option<[u8; 4]>),
}

/// Encode `name` as a DNS QNAME (length-prefixed labels + a zero) into `out`,
/// returning the bytes written. `None` for anything malformed or too long —
/// a name is caller-supplied text now, so this is the only place that gets to
/// decide it is not a name.
fn dns_encode_name(name: &str, out: &mut [u8]) -> Option<usize> {
    let b = name.as_bytes();
    if b.is_empty() || b.len() > 200 {
        return None;
    }
    let mut n = 0usize;
    let mut start = 0usize;
    let mut i = 0usize;
    loop {
        let at_end = i == b.len();
        if at_end || b[i] == b'.' {
            let l = i - start;
            if at_end && l == 0 && n > 0 {
                break; // a trailing dot: "example.com." is the same name
            }
            if l == 0 || l > 63 {
                return None;
            }
            if n + 1 + l + 1 > out.len() {
                return None;
            }
            out[n] = l as u8;
            out[n + 1..n + 1 + l].copy_from_slice(&b[start..i]);
            n += 1 + l;
            start = i + 1;
            if at_end {
                break;
            }
        }
        i += 1;
    }
    out[n] = 0;
    Some(n + 1)
}

/// Resolve `name` via a raw DNS A-record query to SLIRP's built-in DNS
/// (10.0.2.3:53) over UDP. Reuses ARP (gateway MAC) + IPv4. UDP checksum is 0
/// (legal/optional for IPv4). Minimal DNS — not a resolver.
///
/// Before 2.767 this walked the response far enough to COUNT the answers and
/// then returned `bool`: the address was in the datagram it had just parsed and
/// was thrown away (measured, not read out of the source —
/// `docs/evidence-2.767-dest-probe.log`). It now hands back what it found.
/// A caller that can be stopped (Dira, architect's verdict on BROWSER_PLAN.md, Q2: "every Dira wait must check the
/// close request and return within 100 ms of it") sets this while it waits on the network; the DNS, TCP open and
/// TCP dial waits ask it every 256 spins and after each run of data. `None`, the default, leaves every wait exactly
/// as it was. The function itself keeps its own pace (Dira looks at the desk at most every 10 ms).
static mut NET_ABORT: Option<fn() -> bool> = None;

/// Set or clear the hook above (kernel context, one caller at a time).
pub fn set_net_abort(f: Option<fn() -> bool>) {
    // SAFETY: a plain store to a static read only by this file's waits, kernel context.
    unsafe { write_volatile(addr_of_mut!(NET_ABORT), f) }
}

/// The caller asked the current wait to stop.
fn net_abort() -> bool {
    // SAFETY: a plain load of the static above.
    unsafe { read_volatile(addr_of!(NET_ABORT)) }.map_or(false, |f| f())
}

fn dns_query(name: &str) -> DnsOutcome {
    #[cfg(feature = "pc")]
    if crate::afrivpn::killswitch_blocks_egress([10, 0, 2, 3], false, false) {
        return DnsOutcome::NoResponse;
    }
    if !net_present() {
        return DnsOutcome::NoResponse;
    }
    // SAFETY: exclusive kernel-context access to the device + rings/buffers.
    unsafe {
        if !GW_KNOWN {
            net_arp_probe();
        }
        if !GW_KNOWN {
            crate::kprintln!("[net] dns: could not resolve the gateway MAC");
            return DnsOutcome::NoResponse;
        }
        let base = NET_BASE;
        let dns_id: u16 = 0x1234;

        // DNS query message: 12-byte header + question(<name>, A, IN).
        let mut dns = [0u8; 256];
        dns[0] = (dns_id >> 8) as u8;
        dns[1] = dns_id as u8;
        dns[2] = 0x01; // flags: recursion desired
        dns[5] = 1; // qdcount = 1
        let qlen = match dns_encode_name(name, &mut dns[12..]) {
            Some(l) => l,
            None => {
                crate::kprintln!("[net] dns: '{}' is not a name this stack can ask about", name);
                return DnsOutcome::NoResponse;
            }
        };
        let mut n = 12 + qlen;
        dns[n + 1] = 1; // QTYPE = A
        dns[n + 3] = 1; // QCLASS = IN
        n += 4;
        let dns_len = n;

        let udp_len = 8 + dns_len;
        let ip_total = 20 + udp_len;
        let mut ip = [0u8; 20];
        ip[0] = 0x45;
        ip[2] = (ip_total >> 8) as u8;
        ip[3] = ip_total as u8;
        ip[8] = 64;
        ip[9] = 17; // UDP
        ip[12] = 10; ip[13] = 0; ip[14] = 2; ip[15] = 15; // src 10.0.2.15
        ip[16] = 10; ip[17] = 0; ip[18] = 2; ip[19] = 3; // dst 10.0.2.3 (SLIRP DNS)
        let ipck = inet_checksum(&ip);
        ip[10] = (ipck >> 8) as u8;
        ip[11] = ipck as u8;

        let tx = addr_of_mut!(TX_BUF) as *mut u8;
        for i in 0..VNET_HDR {
            *tx.add(i) = 0;
        }
        let f = tx.add(VNET_HDR);
        for i in 0..6 {
            *f.add(i) = GW_MAC[i];
            *f.add(6 + i) = NET_MAC[i];
        }
        *f.add(12) = 0x08;
        *f.add(13) = 0x00; // IPv4
        for i in 0..20 {
            *f.add(14 + i) = ip[i];
        }
        // UDP header at offset 34.
        *f.add(34) = 0x13; // src port 5000
        *f.add(35) = 0x88;
        *f.add(36) = 0x00; // dst port 53
        *f.add(37) = 0x35;
        *f.add(38) = (udp_len >> 8) as u8;
        *f.add(39) = udp_len as u8;
        *f.add(40) = 0; // checksum 0 (optional for IPv4 UDP)
        *f.add(41) = 0;
        for i in 0..dns_len {
            *f.add(42 + i) = dns[i];
        }
        let frame_len = 14 + 20 + 8 + dns_len;

        let base_rx = used_idx(addr_of!(NET_RX_USED.idx));
        let txd = addr_of_mut!(NET_TX_DESC) as *mut Desc;
        write_volatile(
            txd.add(0),
            Desc { addr: addr_of_mut!(TX_BUF) as u64, len: (VNET_HDR + frame_len) as u32, flags: 0, next: 0 },
        );
        let tidx = read_volatile(addr_of!(NET_TX_AVAIL.idx));
        let tring = addr_of_mut!(NET_TX_AVAIL.ring) as *mut u16;
        write_volatile(tring.add((tidx as usize) % QSZ), 0);
        dsb();
        write_volatile(addr_of_mut!(NET_TX_AVAIL.idx), tidx.wrapping_add(1));
        dsb();
        w(base, R_QUEUE_NOTIFY, 1);
        crate::kprintln!("[net] dns query {} -> 10.0.2.3:53 (UDP)", name);

        let mut cur = base_rx;
        let mut wait = Wait::new(DNS_WAIT_MS);
        loop {
            if used_idx(addr_of!(NET_RX_USED.idx)) != cur {
                let uring = addr_of!(NET_RX_USED.ring) as *const UsedElem;
                let elem = read_volatile(uring.add((cur as usize) % QSZ));
                cur = cur.wrapping_add(1);
                RX_RAW_COUNT += 1;
                let _slot = RxSlot(elem.id);
                if let Some(u) = crate::netparse::udp(rx_bytes(&elem)) {
                    if u.sport == 53 {
                        let (rid, ancount) = crate::netparse::dns_header(u.payload).unwrap_or((!dns_id, 0));
                        if rid == dns_id && ancount >= 1 {
                            RX_COUNT += 1;
                            // Byte-identical to the pre-2.767 line when `name` is
                            // "example.com" — green suite `net-test` greps the
                            // "UDP round-trip OK" fragment of it (net-test.sh:35).
                            crate::kprintln!(
                                "[net] DNS response for {} received (UDP round-trip OK), {} answer(s)",
                                name, ancount
                            );
                            // The answer section is walked only inside the UDP payload that arrived
                            // (bounded by the frame, the IP total length and the UDP length; gap G1).
                            let a = crate::netparse::dns_first_a(u.payload);
                            match a {
                                Some(ip) => crate::kprintln!(
                                    "[net] DNS A {}.{}.{}.{} for {}",
                                    ip[0], ip[1], ip[2], ip[3], name
                                ),
                                None => crate::kprintln!(
                                    "[net] dns: {} answer(s) for {}, none of them an A record",
                                    ancount, name
                                ),
                            }
                            return DnsOutcome::Answered(a);
                        }
                    }
                }
            }
            if wait.turns() & 0xFF == 0 && net_abort() {
                crate::kprintln!("[net] dns: stopped by the caller");
                return DnsOutcome::NoResponse;
            }
            if wait.over() {
                crate::kprintln!("[net] dns: no response within timeout (no answer in {} s)", DNS_WAIT_MS / 1000);
                return DnsOutcome::NoResponse;
            }
        }
    }
}

/// `net dns` — resolve `example.com` and report whether the round trip
/// completed. The pre-2.767 signature, kept verbatim because `nia.rs:2447`
/// gates a WASM host call on it and suite `net-test` greps its output.
pub fn net_dns() -> bool {
    matches!(dns_query("example.com"), DnsOutcome::Answered(_))
}

/// Resolve `name` to a single IPv4 address, or `None` if the resolver did not
/// answer or answered without an A record. This is step (c) of 2.767: the
/// address the kernel resolved is now something a CALLER can be handed, which
/// is what turns `net tcp send <host>:<port>` into a destination by name.
pub fn net_dns_resolve(name: &str) -> Option<[u8; 4]> {
    match dns_query(name) {
        DnsOutcome::Answered(a) => a,
        DnsOutcome::NoResponse => None,
    }
}

// ---------------------------------------------------------------------------
// DHCP client: acquire an IP lease from the network's DHCP server (QEMU SLIRP
// offers 10.0.2.15 / gw 10.0.2.2 / dns 10.0.2.3). Four-packet exchange over UDP
// (client port 68 -> server port 67), broadcast, reusing the same virtio-net TX/
// RX path as ping/DNS. Fixed xid, no RNG needed. UDP checksum 0 (legal on IPv4).
// ---------------------------------------------------------------------------

static mut DHCP_IP: [u8; 4] = [0; 4]; // our leased address (yiaddr)
static mut DHCP_MASK: [u8; 4] = [0; 4];
static mut DHCP_GW: [u8; 4] = [0; 4];
static mut DHCP_DNS: [u8; 4] = [0; 4];
static mut DHCP_SRV: [u8; 4] = [0; 4]; // DHCP server id (option 54)
static mut DHCP_HAVE: bool = false;
#[cfg(feature = "pc")]
static mut DHCP_SERVER_MAC: [u8; 6] = [0; 6];
#[cfg(feature = "pc")]
static mut ARP_CACHE: [([u8; 4], [u8; 6]); 4] = [([0; 4], [0; 6]); 4];
#[cfg(feature = "pc")]
static mut ARP_CACHE_NEXT: usize = 0;

#[cfg(feature = "pc")]
unsafe fn arp_cache_put(ip: [u8; 4], mac: [u8; 6]) {
    if ip == [0; 4] || mac == [0; 6] || (mac[0] & 1) != 0 {
        return;
    }
    for e in (&mut *addr_of_mut!(ARP_CACHE)).iter_mut() {
        if e.0 == ip {
            e.1 = mac;
            return;
        }
    }
    if let Some(empty) = (&mut *addr_of_mut!(ARP_CACHE)).iter_mut().find(|e| e.0 == [0; 4]) {
        *empty = (ip, mac);
        return;
    }
    let idx = ARP_CACHE_NEXT % 4;
    ARP_CACHE[idx] = (ip, mac);
    ARP_CACHE_NEXT = ARP_CACHE_NEXT.wrapping_add(1);
}

#[cfg(feature = "pc")]
unsafe fn arp_cache_get(ip: &[u8; 4]) -> Option<[u8; 6]> {
    if *ip == [0; 4] {
        return None;
    }
    for &(cip, cmac) in (&*addr_of!(ARP_CACHE)).iter() {
        if cip == *ip && cmac != [0; 6] {
            return Some(cmac);
        }
    }
    if GW_KNOWN && *ip == DHCP_GW && GW_MAC != [0; 6] {
        return Some(GW_MAC);
    }
    None
}

#[cfg(feature = "pc")]
fn ipv4_sender_mac(fr: &[u8], expected_ip: &[u8; 4]) -> Option<[u8; 6]> {
    if fr.len() < 34 || fr[12] != 0x08 || fr[13] != 0x00 || (fr[14] >> 4) != 4 {
        return None;
    }
    if &fr[26..30] != expected_ip {
        return None;
    }
    let mut mac = [0u8; 6];
    mac.copy_from_slice(&fr[6..12]);
    if mac == [0; 6] || (mac[0] & 1) != 0 {
        return None;
    }
    Some(mac)
}

const DHCP_XID: u32 = 0x3903_F326; // fixed, nonzero transaction id

/// Build a DHCP/BOOTP message at `out`, returning its length. `msgtype` is 1
/// (DISCOVER) or 3 (REQUEST); REQUEST adds option 50 (requested IP) + 54 (server).
unsafe fn build_dhcp(
    out: *mut u8,
    msgtype: u8,
    req_ip: Option<[u8; 4]>,
    srv_id: Option<[u8; 4]>,
    broadcast: bool,
) -> usize {
    for i in 0..240 {
        *out.add(i) = 0;
    }
    *out.add(0) = 1; // op = BOOTREQUEST
    *out.add(1) = 1; // htype = Ethernet
    *out.add(2) = 6; // hlen
    *out.add(4) = (DHCP_XID >> 24) as u8;
    *out.add(5) = (DHCP_XID >> 16) as u8;
    *out.add(6) = (DHCP_XID >> 8) as u8;
    *out.add(7) = DHCP_XID as u8;
    *out.add(10) = if broadcast { 0x80 } else { 0x00 }; // flags: broadcast or unicast reply (RFC 2131)
    for i in 0..6 {
        *out.add(28 + i) = NET_MAC[i]; // chaddr = our MAC
    }
    // Magic cookie (99.130.83.99) then options.
    *out.add(236) = 0x63;
    *out.add(237) = 0x82;
    *out.add(238) = 0x53;
    *out.add(239) = 0x63;
    let mut o = 240;
    *out.add(o) = 53; // option 53: DHCP message type
    *out.add(o + 1) = 1;
    *out.add(o + 2) = msgtype;
    o += 3;
    if let Some(ip) = req_ip {
        *out.add(o) = 50; // requested IP address
        *out.add(o + 1) = 4;
        for i in 0..4 {
            *out.add(o + 2 + i) = ip[i];
        }
        o += 6;
    }
    if let Some(sid) = srv_id {
        *out.add(o) = 54; // server identifier
        *out.add(o + 1) = 4;
        for i in 0..4 {
            *out.add(o + 2 + i) = sid[i];
        }
        o += 6;
    }
    *out.add(o) = 55; // parameter request list
    *out.add(o + 1) = 3;
    *out.add(o + 2) = 1; // subnet mask
    *out.add(o + 3) = 3; // router
    *out.add(o + 4) = 6; // DNS
    o += 5;
    *out.add(o) = 255; // end
    o + 1
}

/// Wrap a freshly built DHCP payload in Ethernet(broadcast)/IPv4/UDP and transmit.
unsafe fn send_dhcp(
    base: u64,
    msgtype: u8,
    req_ip: Option<[u8; 4]>,
    srv_id: Option<[u8; 4]>,
    broadcast: bool,
) {
    let tx = addr_of_mut!(TX_BUF) as *mut u8;
    for i in 0..VNET_HDR {
        *tx.add(i) = 0;
    }
    let f = tx.add(VNET_HDR);
    // Build the DHCP payload first (at offset 42) so we know its length.
    let dhcp_len = build_dhcp(f.add(42), msgtype, req_ip, srv_id, broadcast);
    let udp_len = 8 + dhcp_len;
    let ip_total = 20 + udp_len;

    // Ethernet: dst broadcast, src us, IPv4.
    for i in 0..6 {
        *f.add(i) = 0xff;
        *f.add(6 + i) = NET_MAC[i];
    }
    *f.add(12) = 0x08;
    *f.add(13) = 0x00;

    // IPv4 header (src 0.0.0.0 -> dst 255.255.255.255).
    let mut ip = [0u8; 20];
    ip[0] = 0x45;
    ip[2] = (ip_total >> 8) as u8;
    ip[3] = ip_total as u8;
    ip[8] = 64;
    ip[9] = 17; // UDP
    ip[16] = 255;
    ip[17] = 255;
    ip[18] = 255;
    ip[19] = 255;
    let ipck = inet_checksum(&ip);
    ip[10] = (ipck >> 8) as u8;
    ip[11] = ipck as u8;
    for i in 0..20 {
        *f.add(14 + i) = ip[i];
    }

    // UDP header: src 68, dst 67, checksum 0.
    *f.add(34) = 0;
    *f.add(35) = 68;
    *f.add(36) = 0;
    *f.add(37) = 67;
    *f.add(38) = (udp_len >> 8) as u8;
    *f.add(39) = udp_len as u8;
    *f.add(40) = 0;
    *f.add(41) = 0;

    let frame_len = 14 + 20 + 8 + dhcp_len;
    let txd = addr_of_mut!(NET_TX_DESC) as *mut Desc;
    write_volatile(
        txd.add(0),
        Desc { addr: addr_of_mut!(TX_BUF) as u64, len: (VNET_HDR + frame_len) as u32, flags: 0, next: 0 },
    );
    let tidx = read_volatile(addr_of!(NET_TX_AVAIL.idx));
    let tring = addr_of_mut!(NET_TX_AVAIL.ring) as *mut u16;
    write_volatile(tring.add((tidx as usize) % QSZ), 0);
    dsb();
    write_volatile(addr_of_mut!(NET_TX_AVAIL.idx), tidx.wrapping_add(1));
    dsb();
    w(base, R_QUEUE_NOTIFY, 1);
}

/// Read a received DHCP reply (crate::netparse::dhcp, bounded by the frame). Fills the DHCP_* statics (yiaddr
/// and the options present) and returns the DHCP message type (option 53), or 0 if this is not a DHCP reply for
/// our transaction.
unsafe fn parse_dhcp(fr: &[u8]) -> u8 {
    let d = match crate::netparse::dhcp(fr, DHCP_XID) {
        Some(d) => d,
        None => return 0, // not a BOOTREPLY for us
    };
    #[cfg(feature = "pc")]
    if fr.len() >= 14 {
        let mut smac = [0u8; 6];
        smac.copy_from_slice(&fr[6..12]);
        if smac != [0; 6] && (smac[0] & 1) == 0 {
            DHCP_SERVER_MAC = smac;
        }
    }
    DHCP_IP = d.yiaddr;
    if let Some(v) = d.server {
        DHCP_SRV = v;
    } else if fr.len() >= 30 && fr[12] == 0x08 && fr[13] == 0x00 && fr[26..30] != [0; 4] {
        DHCP_SRV.copy_from_slice(&fr[26..30]);
    }
    if let Some(v) = d.mask {
        DHCP_MASK = v;
    }
    if let Some(v) = d.router {
        DHCP_GW = v;
    }
    if let Some(v) = d.dns {
        DHCP_DNS = v;
    }
    d.msgtype
}

/// Wait (bounded by `wait_ms`) for a DHCP reply of `want_type` addressed to UDP port 68.
unsafe fn recv_dhcp_ms(base_rx: u16, want_type: u8, wait_ms: u64, yield_cpu: bool) -> bool {
    let mut cur = base_rx;
    let mut wait = Wait::new(wait_ms);
    loop {
        if used_idx(addr_of!(NET_RX_USED.idx)) != cur {
            let uring = addr_of!(NET_RX_USED.ring) as *const UsedElem;
            let elem = read_volatile(uring.add((cur as usize) % QSZ));
            cur = cur.wrapping_add(1);
            RX_RAW_COUNT += 1;
            let _slot = RxSlot(elem.id);
            let fr = rx_bytes(&elem);
            if crate::netparse::udp(fr).map_or(false, |u| u.dport == 68) && parse_dhcp(fr) == want_type {
                RX_COUNT += 1;
                return true;
            }
        }
        if wait.turns() & 0xFF == 0 && net_abort() {
            return false;
        }
        if wait.over() {
            return false;
        }
        if yield_cpu {
            core::hint::spin_loop();
        }
    }
}

/// Shared multi-try DISCOVER/OFFER/REQUEST/ACK loop (tries unicast reply first, then broadcast fallback).
unsafe fn dhcp_exchange(base: u64, stoppable: bool) -> bool {
    const ATTEMPTS: [(bool, u64); 3] = [(false, 2000), (false, 2000), (true, DHCP_WAIT_MS)];
    for (idx, &(broadcast, wait_ms)) in ATTEMPTS.iter().enumerate() {
        DHCP_IP = [0; 4];
        DHCP_MASK = [0; 4];
        DHCP_GW = [0; 4];
        DHCP_DNS = [0; 4];
        DHCP_SRV = [0; 4];
        #[cfg(feature = "pc")]
        {
            DHCP_SERVER_MAC = [0; 6];
            ARP_CACHE = [([0; 4], [0; 6]); 4];
        }
        #[cfg(feature = "pc")]
        rx_reclaim();
        let base_rx = used_idx(addr_of!(NET_RX_USED.idx));
        send_dhcp(base, 1, None, None, broadcast); // DISCOVER
        crate::kprintln!(
            "[net] DHCP DISCOVER sent ({}, try {}/{}, xid {:#010x})",
            if broadcast { "broadcast" } else { "unicast" },
            idx + 1,
            ATTEMPTS.len(),
            DHCP_XID
        );
        if !recv_dhcp_ms(base_rx, 2, wait_ms, stoppable) {
            crate::kprintln!("[net] DHCP: no OFFER within {} ms (try {}/{})", wait_ms, idx + 1, ATTEMPTS.len());
            if net_abort() {
                return false;
            }
            continue;
        }
        let offered = DHCP_IP;
        let server = DHCP_SRV;
        crate::kprintln!(
            "[net] DHCP OFFER: {}.{}.{}.{} (server {}.{}.{}.{})",
            offered[0], offered[1], offered[2], offered[3],
            server[0], server[1], server[2], server[3]
        );

        let base_rx2 = used_idx(addr_of!(NET_RX_USED.idx));
        send_dhcp(base, 3, Some(offered), Some(server), broadcast); // REQUEST
        crate::kprintln!("[net] DHCP REQUEST sent (requesting {}.{}.{}.{})",
            offered[0], offered[1], offered[2], offered[3]);
        if !recv_dhcp_ms(base_rx2, 5, wait_ms, stoppable) {
            crate::kprintln!("[net] DHCP: no ACK within {} ms (try {}/{})", wait_ms, idx + 1, ATTEMPTS.len());
            if net_abort() {
                return false;
            }
            continue;
        }
        if DHCP_MASK == [0; 4] {
            DHCP_MASK = [255, 255, 255, 0];
        }
        if DHCP_GW == [0; 4] && DHCP_SRV != [0; 4] {
            DHCP_GW = DHCP_SRV;
        }
        if DHCP_DNS == [0; 4] {
            DHCP_DNS = if DHCP_GW != [0; 4] { DHCP_GW } else { [1, 1, 1, 1] };
        }
        DHCP_HAVE = true;
        crate::kprintln!(
            "[net] DHCP: IP {}.{}.{}.{}, mask {}.{}.{}.{}, gw {}.{}.{}.{}, dns {}.{}.{}.{}",
            DHCP_IP[0], DHCP_IP[1], DHCP_IP[2], DHCP_IP[3],
            DHCP_MASK[0], DHCP_MASK[1], DHCP_MASK[2], DHCP_MASK[3],
            DHCP_GW[0], DHCP_GW[1], DHCP_GW[2], DHCP_GW[3],
            DHCP_DNS[0], DHCP_DNS[1], DHCP_DNS[2], DHCP_DNS[3]
        );
        #[cfg(feature = "pc")]
        {
            GW_KNOWN = false;
            if stoppable && DHCP_GW != [0; 4] {
                if let Some(mac) = arp_resolve(&DHCP_GW, &DHCP_IP) {
                    GW_MAC = mac;
                    GW_KNOWN = true;
                    arp_cache_put(DHCP_GW, mac);
                } else if DHCP_SERVER_MAC != [0; 6] {
                    // Phone hotspots often proxy DHCP without answering follow-up broadcast ARP requests.
                    GW_MAC = DHCP_SERVER_MAC;
                    GW_KNOWN = true;
                    arp_cache_put(DHCP_GW, DHCP_SERVER_MAC);
                }
            }
            if DHCP_SRV != [0; 4] && DHCP_SERVER_MAC != [0; 6] {
                arp_cache_put(DHCP_SRV, DHCP_SERVER_MAC);
            }
        }
        return true;
    }
    crate::kprintln!("[net] DHCP: no OFFER within timeout");
    false
}

/// Run a DHCP DISCOVER/OFFER/REQUEST/ACK exchange and print the acquired lease.
pub fn net_dhcp() -> bool {
    if !net_present() {
        crate::kprintln!("[net] dhcp: no virtio-net device");
        return false;
    }
    // SAFETY: exclusive kernel-context access to the device + rings/buffers.
    unsafe { dhcp_exchange(NET_BASE, false) }
}

/// The DHCP-leased IP address, or 0.0.0.0 if no lease has been acquired.
pub fn dhcp_ip() -> [u8; 4] {
    // SAFETY: scalar read of a static written only by net_dhcp on this core.
    unsafe {
        if DHCP_HAVE {
            DHCP_IP
        } else {
            [0; 4]
        }
    }
}

/// The DHCP-leased gateway, or 0.0.0.0 if no lease has been acquired.
pub fn dhcp_gw() -> [u8; 4] {
    // SAFETY: scalar read of a static written only by net_dhcp on this core.
    unsafe {
        if DHCP_HAVE {
            DHCP_GW
        } else {
            [0; 4]
        }
    }
}

/// The DHCP-leased DNS server, or 0.0.0.0 if no lease has been acquired.
pub fn dhcp_dns() -> [u8; 4] {
    // SAFETY: scalar read of a static written only by net_dhcp on this core.
    unsafe {
        if DHCP_HAVE {
            DHCP_DNS
        } else {
            [0; 4]
        }
    }
}

/// The DHCP-leased subnet mask, or 0.0.0.0 if no lease has been acquired.
pub fn dhcp_mask() -> [u8; 4] {
    // SAFETY: scalar read of a static written only by net_dhcp on this core.
    unsafe {
        if DHCP_HAVE {
            DHCP_MASK
        } else {
            [0; 4]
        }
    }
}

// ---------------------------------------------------------------------------
// TCP: the active open, and then data on the connection it opens.
//
// The segment layer is a PURE builder (`build_tcp_frame`) with the virtqueue
// submission wrapped around it. That split is the point: the checksum used to
// live inside a function that also drove a virtqueue, so the only way to check
// it was to boot with a network and read a packet capture — a payload of the
// wrong length, or an odd one, was a thing you found on the wire or not at all.
// `net tcp test` now runs the builder against synthetic segments on any boot.
//
// Above it, `tcp_open` performs the three-way handshake, `net_tcp_data` sends a
// payload on the established connection and reads the peer's answer, and
// `tcp_close` performs the ACTIVE CLOSE that ends it — FIN from this side,
// FIN_WAIT_1 → FIN_WAIT_2 → TIME_WAIT — so a connection is finished rather than
// abandoned when the shell command returns. An abandoned connection is not a
// harmless loose end: the peer sits in ESTABLISHED with a read that never
// returns EOF, and the four segments that end a session are exactly where a
// stack that only ever opened one has never had to get its sequence numbers
// right (our FIN consumes a sequence number of its own, on top of the payload).
//
// The data segment is also the first thing this stack RETRANSMITS. Until now
// every segment was sent exactly once, which is only correct on a wire that
// never loses one — and the loss case is not an exotic failure, it is the
// ordinary condition TCP exists to hide. The ACK wait is now armed with a
// retransmit timer read off CNTPCT (`TCP_RTO_MS`, doubled after each attempt,
// `TCP_MAX_RETX` attempts), and a segment nobody acknowledged is sent again
// with its ORIGINAL sequence number, so a peer that missed the first copy
// receives the same bytes at the same place in the stream rather than a hole
// followed by new data.
//
// Still NOT a TCP state machine: one connection at a time, retransmission of
// the data segment ONLY (a lost SYN or FIN is still a dead connection), no
// window management, no congestion control, no reassembly of out-of-order
// segments, no real TIME_WAIT dwell (the state is reached and named, not held
// for 2 MSL), and no listening side.
// ---------------------------------------------------------------------------

/// The largest payload a segment will carry. `TX_BUF` is 2048 bytes and a frame
/// costs 12 (virtio header) + 54 (Ethernet + IPv4 + TCP, no options) on top of
/// the payload, so this is far inside the buffer *and* inside one 1500-byte
/// Ethernet MTU — which matters because nothing here segments or fragments: a
/// payload that did not fit would be a frame the peer never sees, not a second
/// packet.
pub const TCP_MAX_PAYLOAD: usize = 512;
/// PC `SYS_TCP_SEND` (`73`) max payload (`AFR-0001` §7.6/§7.9): segmented transparently on wire to `<= MSS`.
#[cfg(feature = "pc")]
pub const TCP_SEND_MAX: usize = 4096;

/// Ethernet + IPv4 + TCP headers, none of them carrying options.
const TCP_FRAME_MIN: usize = 14 + 20 + 20;

/// The SLIRP gateway, 10.0.2.2 — until 2.767 this address was not a value at all
/// but a set of literals compiled into `build_tcp_frame`. It is still the only
/// destination the PASSIVE paths use (`net tcp listen` / `net tcp serve` answer
/// whoever dialled them, and behind user-mode networking that is always the
/// gateway), so those call sites name it explicitly rather than inherit it: a
/// reply addressed to the caller's real source IP is a later milestone, and a
/// default parameter would have hidden which paths still cannot choose.
pub const GW_IP: [u8; 4] = [10, 0, 2, 2];

/// Build an Ethernet + IPv4 + TCP frame from 10.0.2.15:`src_port` to
/// `dst_ip`:`dst_port` into `buf`, returning the frame length
/// (`TCP_FRAME_MIN + data.len()`).
///
/// Pure — no MMIO, no device state, nothing but the bytes handed in.
///
/// **`dst_ip` is written TWICE and only one of the writes is visible.** It goes
/// into the IPv4 header, which is what a capture shows, *and* into the TCP
/// pseudo-header, which exists only for the length of a checksum. Move the IP
/// header alone and every segment leaves with a correct-looking destination and
/// a checksum computed over the old one — the peer discards it in silence and
/// the fault presents as "the network is broken" rather than as "the checksum is
/// wrong". The two writes below are deliberately adjacent to the same argument
/// for that reason (design-2.767 §2(a)).
///
/// Returns **0** if the payload is over `TCP_MAX_PAYLOAD` or `buf` cannot hold
/// the frame. Zero rather than a truncated frame: a short write here is a
/// segment whose IP total length disagrees with the bytes behind it, which the
/// peer reads as a checksum failure at best and as somebody else's data at
/// worst. A caller that ignores the 0 transmits nothing.
fn build_tcp_frame(
    buf: &mut [u8],
    dst_mac: &[u8; 6],
    src_mac: &[u8; 6],
    dst_ip: &[u8; 4],
    src_port: u16,
    dst_port: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    data: &[u8],
) -> usize {
    build_tcp_frame_seg(buf, dst_mac, src_mac, dst_ip, src_port, dst_port, seq, ack, flags, TCP_MAX_PAYLOAD, data)
}

fn build_tcp_frame_seg(
    buf: &mut [u8],
    dst_mac: &[u8; 6],
    src_mac: &[u8; 6],
    dst_ip: &[u8; 4],
    src_port: u16,
    dst_port: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    max_seg: usize,
    data: &[u8],
) -> usize {
    if data.len() > max_seg || buf.len() < TCP_FRAME_MIN + data.len() {
        return 0;
    }

    // TCP header (20 bytes, no options). The checksum field stays zero while it
    // is summed, which is what makes the receiver's sum-to-zero check work.
    let mut tcp = [0u8; 20];
    tcp[0] = (src_port >> 8) as u8;
    tcp[1] = src_port as u8;
    tcp[2] = (dst_port >> 8) as u8;
    tcp[3] = dst_port as u8;
    tcp[4] = (seq >> 24) as u8;
    tcp[5] = (seq >> 16) as u8;
    tcp[6] = (seq >> 8) as u8;
    tcp[7] = seq as u8;
    tcp[8] = (ack >> 24) as u8;
    tcp[9] = (ack >> 16) as u8;
    tcp[10] = (ack >> 8) as u8;
    tcp[11] = ack as u8;
    tcp[12] = 0x50; // data offset = 5 32-bit words (20 bytes)
    tcp[13] = flags;
    tcp[14] = 0xff;
    tcp[15] = 0xff; // window

    // Pseudo-header: src, dst, zero, protocol, TCP length — and the TCP length
    // is the header PLUS the payload, the part a data-less implementation never
    // had to get right because 20 was a constant.
    let seg_len = 20 + data.len();
    let mut pseudo = [0u8; 12];
    pseudo[0] = 10;
    pseudo[1] = 0;
    pseudo[2] = 2;
    pseudo[3] = 15; // src 10.0.2.15
    pseudo[4..8].copy_from_slice(dst_ip); // WRITE 1 of 2 — the invisible one
    pseudo[9] = 6; // protocol TCP
    pseudo[10] = (seg_len >> 8) as u8;
    pseudo[11] = seg_len as u8;

    // Summed in three pieces rather than copied into one scratch buffer. Only
    // the LAST piece may have an odd length (the pad byte is only correct at the
    // very end of the summed data) and only the payload can be odd, so the order
    // pseudo → header → data is the order that is allowed to work.
    let mut sum = inet_sum_add(0, &pseudo);
    sum = inet_sum_add(sum, &tcp);
    sum = inet_sum_add(sum, data);
    let tck = inet_sum_fold(sum);
    tcp[16] = (tck >> 8) as u8;
    tcp[17] = tck as u8;

    // IPv4 header (proto 6). Total length covers the payload too.
    let ip_total = 20 + seg_len;
    let mut ip = [0u8; 20];
    ip[0] = 0x45;
    ip[2] = (ip_total >> 8) as u8;
    ip[3] = ip_total as u8;
    #[cfg(feature = "pc")]
    {
        let tp = crate::afrivpn::tcp_params();
        let ipid = crate::afrivpn::next_ipid_be();
        ip[4] = ipid[0];
        ip[5] = ipid[1];
        if tp.df {
            ip[6] = 0x40;
        }
        ip[8] = tp.ttl;
    }
    #[cfg(not(feature = "pc"))]
    {
        ip[8] = 64;
    }
    ip[9] = 6; // TCP
    ip[12] = 10;
    ip[13] = 0;
    ip[14] = 2;
    ip[15] = 15;
    ip[16..20].copy_from_slice(dst_ip); // WRITE 2 of 2 — the visible one
    let ipck = inet_checksum(&ip);
    ip[10] = (ipck >> 8) as u8;
    ip[11] = ipck as u8;

    for i in 0..6 {
        buf[i] = dst_mac[i];
        buf[6 + i] = src_mac[i];
    }
    buf[12] = 0x08;
    buf[13] = 0x00;
    buf[14..34].copy_from_slice(&ip);
    buf[34..54].copy_from_slice(&tcp);
    buf[54..54 + data.len()].copy_from_slice(data);
    TCP_FRAME_MIN + data.len()
}

/// Build a segment with `build_tcp_frame` and hand it to the TX queue. Returns
/// the frame length, or 0 if the builder refused (nothing is transmitted then).
unsafe fn send_tcp_segment(
    base: u64,
    dst_ip: &[u8; 4],
    src_port: u16,
    dst_port: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    data: &[u8],
) -> usize {
    let tx = addr_of_mut!(TX_BUF) as *mut u8;
    for i in 0..VNET_HDR {
        *tx.add(i) = 0;
    }
    let frame = core::slice::from_raw_parts_mut(tx.add(VNET_HDR), 2048 - VNET_HDR);
    // Copied out by value: the builder takes plain arrays, so it never holds a
    // reference into a mutable static.
    let dmac = read_volatile(addr_of!(GW_MAC));
    // The field report (PC only) talks to a real home network: its own leased
    // address and the next hop's own MAC, for the length of one report.
    #[cfg(feature = "pc")]
    let route = read_volatile(addr_of!(NET_ROUTE));
    #[cfg(feature = "pc")]
    let dmac = match route {
        Some((_, m)) => m,
        None => dmac,
    };
    let smac = read_volatile(addr_of!(NET_MAC));
    let frame_len =
        build_tcp_frame(frame, &dmac, &smac, dst_ip, src_port, dst_port, seq, ack, flags, data);
    if frame_len == 0 {
        return 0;
    }
    // a ring-3 connection's window (Dira S3, shared since S5c): only while a WindowGuard lives; every other frame keeps
    // the builder's 65,535
    set_window(&mut frame[..frame_len]);
    #[cfg(feature = "pc")]
    let frame_len = pc_send_fixups(&mut frame[..], frame_len, flags, route); // M1b: MSS 1460 on a SYN, then the
    // route's source address (set_src_ip); both fix the checksums. pc_send_fixups is at the end of this file, with
    // the rest of M1b's PC-only code, so the ARM image's lines stay where they are.
    let txd = addr_of_mut!(NET_TX_DESC) as *mut Desc;
    write_volatile(
        txd.add(0),
        Desc { addr: addr_of_mut!(TX_BUF) as u64, len: (VNET_HDR + frame_len) as u32, flags: 0, next: 0 },
    );
    let tidx = read_volatile(addr_of!(NET_TX_AVAIL.idx));
    let tring = addr_of_mut!(NET_TX_AVAIL.ring) as *mut u16;
    write_volatile(tring.add((tidx as usize) % QSZ), 0);
    dsb();
    write_volatile(addr_of_mut!(NET_TX_AVAIL.idx), tidx.wrapping_add(1));
    dsb();
    w(base, R_QUEUE_NOTIFY, 1);
    frame_len
}

/// The fields of a received TCP segment (crate::netparse::Seg): ports, sequence space, the sender, and where the
/// payload is in the frame. Its `doff + dlen` never passes the bytes that arrived (gap G1).
use crate::netparse::Seg;

/// The bytes a received element really holds: its buffer after the virtio-net header, `elem.len` long (clamped
/// to the buffer). Every reader of a received frame works on this slice, never on the IP header's length claim.
/// An id the device reports outside the buffer pool is DROPPED (an empty frame, which no reader accepts), never
/// wrapped onto another buffer: `elem.id` and `elem.len` are device input too.
///
/// LIFETIME: the `'static` is a lie the type system cannot check. The slice is valid only until this element's
/// buffer is recycled (`net_rx_recycle`, also run when the element's `RxSlot` drops): from then on the device may
/// write a new frame into the same bytes. Every reader today finishes with the slice before that. A change that
/// keeps received bytes past the recycle (a queue of frames, a reply built later, a pointer stored in a static)
/// must COPY them first (`.to_vec()` or a fixed buffer), never keep this slice.
unsafe fn rx_bytes(elem: &UsedElem) -> &'static [u8] {
    let id = elem.id as usize;
    if id >= NBUF {
        return &[];
    }
    let n = (elem.len as usize).min(2048).saturating_sub(VNET_HDR);
    core::slice::from_raw_parts((addr_of!(RX_BUFS[id]) as *const u8).add(VNET_HDR), n)
}

/// Parse a received frame as IPv4/TCP, or `None` if it is neither or a length in it lies (crate::netparse::tcp).
fn parse_tcp(fr: &[u8]) -> Option<Seg> {
    crate::netparse::tcp(fr)
}

/// Sequence-space "at least": `a >= b` modulo 2^32 (RFC 793's comparison, so an
/// ACK that has wrapped past zero is still recognised as covering our bytes).
fn seq_ge(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) >= 0
}

/// What an active open ended as.
enum TcpOpen {
    /// Handshake complete. `cur` is the RX ring cursor to continue reading from,
    /// so a caller that goes on to send data does not re-read the frames the
    /// handshake already consumed — nor skip one that arrived during it.
    Established { our_seq: u32, our_ack: u32, cur: u16 },
    /// The peer sent RST: nothing is listening. A round trip, but not a session.
    Refused,
    NoReply,
}

/// A device, and a gateway MAC to address a frame to. Shared by every TCP entry
/// point so they refuse for the same reasons in the same words.
unsafe fn tcp_ready(what: &str) -> Option<u64> {
    if !net_present() {
        crate::kprintln!("[net] {}: no virtio-net device", what);
        return None;
    }
    if !GW_KNOWN {
        net_arp_probe();
    }
    if !GW_KNOWN {
        crate::kprintln!("[net] {}: could not resolve the gateway MAC", what);
        return None;
    }
    Some(NET_BASE)
}

/// Send a SYN to `dst_ip`:`dst_port`, await the reply, and complete the
/// three-way handshake with the final ACK.
///
/// The reply is matched on the full 4-tuple — `s.dport == src_port && s.sport
/// == dst_port && s.src == *dst_ip` below. Before 3.704 this checked ports
/// only, so any host on the link that guessed the port pair could finish a
/// connection the dialling side thought it was having with `dst_ip`; probe
/// `scripts/dial-peerip-probe-3704.sh` measured that gap (`DIAL-PORTS-ONLY`,
/// exit 10) before this fix and now measures its close (`DIAL-VERIFIED`,
/// exit 0). This mirrors the passive-side fix (2.769: `s.src != peer_ip`) for
/// the paths the guest DIALS rather than answers.
unsafe fn tcp_open(base: u64, dst_ip: &[u8; 4], src_port: u16, dst_port: u16, iss: u32) -> TcpOpen {
    #[cfg(feature = "pc")]
    if read_volatile(addr_of!(NET_ROUTE)).is_some() {
        rx_reclaim();
    }
    // The cursor is taken BEFORE the send: a reply can land before the notify
    // returns, and a baseline read afterwards misses it (the 2.41 ARP bug).
    let mut cur = used_idx(addr_of!(NET_RX_USED.idx));
    if send_tcp_segment(base, dst_ip, src_port, dst_port, iss, 0, 0x02, &[]) == 0 {
        crate::kprintln!("[net] tcp: could not build the SYN");
        return TcpOpen::NoReply;
    }
    // The address is printed from the ARGUMENT, not from a literal that happens
    // to agree with it: with `dst_ip` = 10.0.2.2 this line is byte-identical to
    // the one suites `tcp` and `tcp-data` have always seen, and with any other
    // address it is the only place the serial says where the segment went.
    crate::kprintln!(
        "[net] TCP SYN sent to {}.{}.{}.{}:{} (seq {:#010x})",
        dst_ip[0], dst_ip[1], dst_ip[2], dst_ip[3], dst_port, iss
    );

    let mut wait = Wait::new(SYN_WAIT_MS);
    loop {
        if used_idx(addr_of!(NET_RX_USED.idx)) != cur {
            let uring = addr_of!(NET_RX_USED.ring) as *const UsedElem;
            let elem = read_volatile(uring.add((cur as usize) % QSZ));
            cur = cur.wrapping_add(1);
            RX_RAW_COUNT += 1;
            let _slot = RxSlot(elem.id);
            let fr = rx_bytes(&elem);
            #[cfg(feature = "pc")]
            if let Some((our_ip, _)) = read_volatile(addr_of!(NET_ROUTE)) {
                arp_answer(fr, &our_ip);
            }
            if let Some(s) = parse_tcp(fr) {
                if s.dport == src_port && s.sport == dst_port && s.src == *dst_ip {
                    RX_COUNT += 1;
                    if s.flags & 0x12 == 0x12 {
                        crate::kprintln!(
                            "[net] TCP SYN/ACK received from {}.{}.{}.{}:{} (their seq {:#010x})",
                            dst_ip[0], dst_ip[1], dst_ip[2], dst_ip[3], dst_port, s.seq
                        );
                        // Our SYN consumed one sequence number; ACK their SYN.
                        let our_seq = iss.wrapping_add(1);
                        let our_ack = s.seq.wrapping_add(1);
                        send_tcp_segment(base, dst_ip, src_port, dst_port, our_seq, our_ack, 0x10, &[]);
                        crate::kprintln!(
                            "[net] TCP ACK sent, connection ESTABLISHED (seq {:#010x} ack {:#010x})",
                            our_seq, our_ack
                        );
                        return TcpOpen::Established { our_seq, our_ack, cur };
                    } else if s.flags & 0x04 != 0 {
                        crate::kprintln!(
                            "[net] TCP RST received from {}.{}.{}.{}:{} (port closed; TCP round-trip proven)",
                            dst_ip[0], dst_ip[1], dst_ip[2], dst_ip[3], dst_port
                        );
                        return TcpOpen::Refused;
                    }
                }
            }
        }
        if wait.turns() & 0xFF == 0 {
            #[cfg(feature = "pc")]
            w(base, R_QUEUE_NOTIFY, 0);
            if net_abort() {
                crate::kprintln!("[net] TCP: stopped by the caller before the peer answered");
                return TcpOpen::NoReply;
            }
        }
        if wait.over() {
            crate::kprintln!("[net] TCP: no reply within timeout (a valid SYN was transmitted; no answer in {} s)", SYN_WAIT_MS / 1000);
            return TcpOpen::NoReply;
        }
    }
}

/// The state an active close reached. Named after RFC 793's states because that
/// is what the serial line reports and what the test greps for: a close that
/// stopped early is a DIFFERENT outcome from one that finished, and "closed"
/// printed unconditionally would hide exactly the failure worth catching.
enum TcpClose {
    /// Our FIN was acknowledged, the peer's FIN arrived and was acknowledged.
    /// The full four-segment exchange. (Or, when the peer had already sent its
    /// FIN before we closed, the CLOSED that ends the LAST_ACK path.)
    Done,
    /// Our FIN was acknowledged, but the peer never sent one — a half-closed
    /// connection this end has finished with. Legal TCP; not a finished session.
    FinWait2,
    /// Nobody acknowledged our FIN. Either the segment did not arrive or the
    /// peer is gone; without retransmission this end cannot tell which.
    FinWait1,
    /// The FIN could not even be built or sent.
    NotSent,
}

/// Close an established connection from THIS side: send FIN|ACK and see the
/// exchange through.
///
/// `our_seq` is the next sequence number we would send (the FIN takes it and
/// consumes one), `our_ack` acknowledges everything read so far, and `cur` is
/// the RX cursor to continue from — the same discipline as `tcp_open`, so no
/// frame that arrived during the data phase is re-read or skipped.
///
/// `peer_fin_seen` says the peer already closed its half and we already ACKed
/// it, which makes this the CLOSE_WAIT → LAST_ACK → CLOSED path instead of
/// FIN_WAIT_1 → FIN_WAIT_2 → TIME_WAIT. Both end the connection; they differ in
/// who went first, and the states are printed as they actually are.
unsafe fn tcp_close_cur(
    base: u64,
    dst_ip: &[u8; 4],
    src_port: u16,
    dst_port: u16,
    our_seq: u32,
    mut our_ack: u32,
    mut cur: u16,
    peer_fin_seen: bool,
) -> (TcpClose, u16) {
    // FIN|ACK, not a bare FIN: on an established connection every segment we
    // send carries the ACK of what we have read.
    if send_tcp_segment(base, dst_ip, src_port, dst_port, our_seq, our_ack, 0x11, &[]) == 0 {
        crate::kprintln!("[net] tcp close: could not build the FIN");
        return (TcpClose::NotSent, cur);
    }
    // Our FIN occupies one sequence number, so the ACK that covers it is one
    // past the byte stream — this is the arithmetic a stack that never closed
    // has never had to be right about.
    let want_ack = our_seq.wrapping_add(1);
    let mut their_fin = peer_fin_seen;
    if peer_fin_seen {
        crate::kprintln!(
            "[net] TCP FIN sent (seq {:#010x} ack {:#010x}), state CLOSE_WAIT -> LAST_ACK",
            our_seq, our_ack
        );
    } else {
        crate::kprintln!(
            "[net] TCP FIN sent (seq {:#010x} ack {:#010x}, expecting ack {:#010x}), state FIN_WAIT_1",
            our_seq, our_ack, want_ack
        );
    }

    let mut fin_acked = false;
    let mut wait = Wait::new(CLOSE_WAIT_MS);
    loop {
        if used_idx(addr_of!(NET_RX_USED.idx)) != cur {
            let uring = addr_of!(NET_RX_USED.ring) as *const UsedElem;
            let elem = read_volatile(uring.add((cur as usize) % QSZ));
            cur = cur.wrapping_add(1);
            RX_RAW_COUNT += 1;
            let _slot = RxSlot(elem.id);
            let fr = rx_bytes(&elem);
            let s = match parse_tcp(fr) {
                Some(s) => s,
                None => {
                    RX_CLO_UNPARSED += 1;
                    continue;
                }
            };
            if s.dport != src_port || s.sport != dst_port || s.src != *dst_ip {
                RX_CLO_OFFTUPLE += 1;
                continue;
            }
            RX_COUNT += 1;
            if s.flags & 0x04 != 0 {
                // A RST also ends the connection, just not politely. Reported as
                // what it is rather than dressed up as a completed close.
                crate::kprintln!("[net] TCP RST during close (the peer aborted, state CLOSED)");
                return (TcpClose::Done, cur);
            }
            // A peer may still send data after our FIN: we closed our sending
            // half, not its. Acknowledge it, or our final ACK names a sequence
            // number that does not account for the bytes it sent.
            if s.dlen > 0 {
                our_ack = s.seq.wrapping_add(s.dlen as u32);
                send_tcp_segment(base, dst_ip, src_port, dst_port, want_ack, our_ack, 0x10, &[]);
                crate::kprintln!(
                    "[net] TCP {} bytes arrived after our FIN (ACKed, ack {:#010x})",
                    s.dlen, our_ack
                );
            }
            // ACK and FIN can be — and from a well-behaved peer usually are —
            // the same segment, so both are checked on every one.
            if !fin_acked && s.flags & 0x10 != 0 && seq_ge(s.ack, want_ack) {
                fin_acked = true;
                if !peer_fin_seen {
                    crate::kprintln!(
                        "[net] TCP our FIN ACKed (their ack {:#010x}), state FIN_WAIT_2",
                        s.ack
                    );
                }
            }
            if !their_fin && s.flags & 0x01 != 0 {
                their_fin = true;
                // Their FIN consumes a sequence number of its own, after any
                // data the same segment carried.
                our_ack = s.seq.wrapping_add(s.dlen as u32).wrapping_add(1);
                send_tcp_segment(base, dst_ip, src_port, dst_port, want_ack, our_ack, 0x10, &[]);
                crate::kprintln!(
                    "[net] TCP peer FIN received (their seq {:#010x}), final ACK sent (ack {:#010x})",
                    s.seq, our_ack
                );
            }
            if fin_acked && their_fin {
                if peer_fin_seen {
                    crate::kprintln!("[net] TCP connection CLOSED (we closed last)");
                } else {
                    crate::kprintln!("[net] TCP connection closed, state TIME_WAIT");
                }
                return (TcpClose::Done, cur);
            }
        }
        if wait.over() {
            if fin_acked {
                crate::kprintln!(
                    "[net] TCP close: our FIN was ACKed but no FIN came back in {} s, state FIN_WAIT_2", CLOSE_WAIT_MS / 1000
                );
                return (TcpClose::FinWait2, cur);
            }
            crate::kprintln!("[net] TCP close: our FIN was not ACKed in {} s, state FIN_WAIT_1", CLOSE_WAIT_MS / 1000);
            return (TcpClose::FinWait1, cur);
        }
    }
}

/// The cursor-less form the two green callers use. `net_tcp_listen` (:2100) and
/// `net_tcp_data` (:2579) each close exactly one connection and then return, so
/// they have nowhere to carry a cursor TO — and leaving their call sites
/// untouched is what keeps suites 678/679 regression checks instead of
/// diff-reading exercises.
unsafe fn tcp_close(
    base: u64,
    dst_ip: &[u8; 4],
    src_port: u16,
    dst_port: u16,
    our_seq: u32,
    our_ack: u32,
    cur: u16,
    peer_fin_seen: bool,
) -> TcpClose {
    tcp_close_cur(base, dst_ip, src_port, dst_port, our_seq, our_ack, cur, peer_fin_seen).0
}

/// Send a TCP SYN to `dst_ip`:`dst_port`, complete the three-way handshake, and
/// stop there. Returns true if the peer answered at all (SYN/ACK or RST).
pub fn net_tcp(dst_ip: [u8; 4], dst_port: u16) -> bool {
    #[cfg(feature = "pc")]
    if crate::afrivpn::killswitch_blocks_egress(dst_ip, false, false) {
        return false;
    }
    // SAFETY: exclusive kernel-context access to the device + rings/buffers.
    unsafe {
        let base = match tcp_ready("tcp") {
            Some(b) => b,
            None => return false,
        };
        match tcp_open(base, &dst_ip, 40001, dst_port, 0x1234_5678) {
            TcpOpen::Established { .. } | TcpOpen::Refused => true,
            TcpOpen::NoReply => false,
        }
    }
}

/// What a passive open ended as. The failures are kept apart because they name
/// different faults: nobody dialed at all, and somebody dialed but never finished
/// the handshake, are not the same defect and must not print the same line.
enum TcpAccept {
    /// The three-way handshake completed from the LISTENING side. `peer_ip` and
    /// `peer_port` are the caller's address and source port — the parts of the
    /// connection this end did not choose, and until 2.769 the address was not
    /// carried at all — and `cur` is the RX cursor to continue from, the same
    /// discipline as `tcp_open`, so the close does not re-read or skip a frame.
    Established { peer_ip: [u8; 4], peer_port: u16, our_seq: u32, our_ack: u32, cur: u16 },
    /// The listen window elapsed with no SYN. Nothing arrived to answer.
    NoSyn,
    /// A SYN was answered with SYN/ACK, but the handshake's third segment never
    /// came — even after the SYN/ACK was retransmitted. Half-open, not open.
    NoAck,
}

/// PASSIVE OPEN: wait `wait_ms` for an inbound SYN on `port`, answer it with
/// SYN/ACK, and complete the handshake when the caller's ACK arrives.
///
/// This is the mirror of `tcp_open`, and the asymmetry is the whole point: an
/// active open chooses both ends of the connection and knows what reply it is
/// waiting for, while a listener is answering a stranger — the peer's port, its
/// initial sequence number and the moment it dials are all its choice, and this
/// end has to read them off the wire rather than assume them.
///
/// The SYN/ACK is RETRANSMITTED on the same timer the data path uses
/// (`TCP_RTO_MS`, doubled, `TCP_MAX_RETX` attempts). It has to be: the SYN/ACK is
/// the one segment in a passive open that only THIS end can resend, and a
/// listener that sent it once sits in SYN_RECEIVED forever when it is lost, while
/// the caller keeps retransmitting a SYN it believes was never heard.
///
/// One connection at a time, still. A second caller arriving mid-handshake is
/// named and ignored rather than silently overwriting the first — this stack has
/// no connection table to put it in, and quietly switching would hand the first
/// caller's ACK to the second caller's handshake.
unsafe fn tcp_accept(base: u64, port: u16, iss: u32, wait_ms: u64, mut cur: u16) -> TcpAccept {
    // `cur` is handed IN rather than read here, and that is not a style choice —
    // it is the 2.41 ARP bug in the one place it bites hardest. Reaching this
    // function costs an ARP probe (`tcp_ready`), and a caller that dials the
    // moment it sees our ARP reply has its SYN in the ring BEFORE this line would
    // have run: a cursor read here starts past that SYN and the listener sits
    // through the whole window with the connection already waiting for it.
    // MEASURED, not feared: with the cursor taken here the first SYN was missed
    // every time and only the peer's RETRANSMITTED SYN was answered (4.0s later).
    // A listener must be listening from before the thing that announced it.
    crate::kprintln!(
        "[net] TCP LISTEN on 10.0.2.15:{}, state LISTEN (waiting {} ms for a SYN)",
        port, wait_ms
    );

    // 0 when the counter frequency is unknown; the spin cap below is then the
    // only bound, exactly as in the retransmit path.
    let listen_until = tcp_rto_deadline(wait_ms);
    let want_ack = iss.wrapping_add(1); // our SYN consumes one sequence number
    // The caller's address, learned from its SYN (2.769). Initialised to the
    // gateway because that is what every reply site assumed before this change,
    // so a path that somehow replied before a SYN was seen behaves exactly as it
    // did — and there is no such path: nothing is sent until `syn_seen`.
    let mut peer_ip = GW_IP;
    let mut peer_port = 0u16;
    let mut our_ack = 0u32;
    let mut syn_seen = false;
    let mut rto_ms = TCP_RTO_MS;
    let mut rto_at = 0u64;
    let mut retx = 0u32;
    let mut quiet = Wait::new(QUIET_MS);

    // design-3.529 §3(a). This is the one place the skip belongs: every listener
    // (`listen`, `serve`, `sink`) samples its cursor before `tcp_ready` and then
    // hands it here, so `tcp_ready`'s ARP has already run and published its mark
    // by the time this line executes — and every one of them gets the fix from
    // this single site. The header comment above still holds unchanged: `cur` is
    // not RE-READ here (that would start past the SYN); it is advanced only over
    // slots a nested consumer has already recycled.
    cur = rx_skip_consumed(cur);

    loop {
        if used_idx(addr_of!(NET_RX_USED.idx)) != cur {
            let uring = addr_of!(NET_RX_USED.ring) as *const UsedElem;
            let elem = read_volatile(uring.add((cur as usize) % QSZ));
            cur = cur.wrapping_add(1);
            RX_RAW_COUNT += 1;
            let _slot = RxSlot(elem.id);
            let fr = rx_bytes(&elem);
            let s = match parse_tcp(fr) {
                Some(s) => s,
                None => {
                    RX_ACC_UNPARSED += 1;
                    continue;
                }
            };
            // Addressed to the port we are listening on, or it is somebody else's
            // conversation — including our own outbound ones, which are still
            // running through the same ring.
            if s.dport != port {
                RX_ACC_OFFPORT += 1;
                continue;
            }
            // 2.769 step (c): the port is the whole test only while there is no
            // connection yet. Once a caller has been accepted, this connection is
            // the full 4-tuple, and a segment from any other address or source
            // port is not part of it — measure-first watched an unrelated host's
            // bytes get read, echoed AND counted as an exchange. A fresh SYN is
            // deliberately let through to the second-SYN guard below, which has
            // its own line to print for it; everything else — RST, ACK, data —
            // belongs to this connection or to nobody.
            let is_syn = s.flags & 0x02 != 0 && s.flags & 0x10 == 0;
            if syn_seen && !is_syn && (s.src != peer_ip || s.sport != peer_port) {
                crate::kprintln!(
                    "[net] TCP segment from {}.{}.{}.{}:{} ignored on port {} (not this connection)",
                    s.src[0], s.src[1], s.src[2], s.src[3], s.sport, port
                );
                RX_ACC_OFFCONN += 1;
                continue;
            }
            RX_COUNT += 1;
            quiet.poke(QUIET_MS); // this connection's own segment: only these restart it
            if s.flags & 0x04 != 0 {
                crate::kprintln!(
                    "[net] TCP RST on listening port {} (the caller aborted before the handshake finished)",
                    port
                );
                return if syn_seen { TcpAccept::NoAck } else { TcpAccept::NoSyn };
            }
            // A SYN with no ACK is a caller dialing. The same caller's SYN again
            // means our SYN/ACK was lost, and is answered the same way.
            if is_syn {
                if syn_seen && (s.src != peer_ip || s.sport != peer_port) {
                    crate::kprintln!(
                        "[net] TCP: a second SYN from {}.{}.{}.{}:{} ignored (one connection at a time)",
                        s.src[0], s.src[1], s.src[2], s.src[3], s.sport
                    );
                    continue;
                }
                peer_ip = s.src;
                peer_port = s.sport;
                // Their SYN consumes one sequence number, so the first byte of
                // their stream is seq + 1 — the arithmetic an end that only ever
                // dialed out has never had to do for somebody else's ISN.
                our_ack = s.seq.wrapping_add(1);
                if send_tcp_segment(base, &peer_ip, port, peer_port, iss, our_ack, 0x12, &[]) == 0 {
                    crate::kprintln!("[net] tcp listen: could not build the SYN/ACK");
                    return TcpAccept::NoAck;
                }
                if syn_seen {
                    crate::kprintln!(
                        "[net] TCP SYN repeated by {}.{}.{}.{}:{}, SYN/ACK sent again",
                        peer_ip[0], peer_ip[1], peer_ip[2], peer_ip[3], peer_port
                    );
                } else {
                    crate::kprintln!(
                        "[net] TCP SYN received from {}.{}.{}.{}:{} (their seq {:#010x}), state SYN_RECEIVED",
                        peer_ip[0], peer_ip[1], peer_ip[2], peer_ip[3], peer_port, s.seq
                    );
                    crate::kprintln!(
                        "[net] TCP SYN/ACK sent (seq {:#010x} ack {:#010x}, expecting ack {:#010x})",
                        iss, our_ack, want_ack
                    );
                }
                syn_seen = true;
                rto_ms = TCP_RTO_MS;
                rto_at = tcp_rto_deadline(rto_ms);
                retx = 0;
                continue;
            }
            // The handshake's third segment: an ACK from the caller that covers
            // our SYN. Anything else on this port before that is not the open.
            if syn_seen && s.sport == peer_port && s.flags & 0x10 != 0 && seq_ge(s.ack, want_ack) {
                // A caller is allowed to put data in that ACK. Those bytes are
                // received whether or not this end wanted them yet, so they are
                // accounted for — an ack that ignored them would name a sequence
                // number the peer has already moved past.
                if s.dlen > 0 {
                    our_ack = s.seq.wrapping_add(s.dlen as u32);
                    crate::kprintln!(
                        "[net] TCP {} byte(s) arrived with the handshake ACK (ack {:#010x})",
                        s.dlen, our_ack
                    );
                }
                crate::kprintln!(
                    "[net] TCP ACK received (their ack {:#010x}), connection ESTABLISHED (seq {:#010x} ack {:#010x})",
                    s.ack, want_ack, our_ack
                );
                return TcpAccept::Established { peer_ip, peer_port, our_seq: want_ack, our_ack, cur };
            }
        }
        // The SYN/ACK retransmit timer. Only armed once a SYN has been answered:
        // there is nothing to resend while still listening.
        if syn_seen && rto_at != 0 && crate::timer::cycles() >= rto_at {
            if retx >= TCP_MAX_RETX {
                crate::kprintln!(
                    "[net] TCP listen: SYN/ACK unacknowledged after {} retransmissions, state SYN_RECEIVED (the caller is gone)",
                    retx
                );
                return TcpAccept::NoAck;
            }
            retx += 1;
            if send_tcp_segment(base, &peer_ip, port, peer_port, iss, our_ack, 0x12, &[]) == 0 {
                crate::kprintln!("[net] TCP listen: retransmit {} could not rebuild the SYN/ACK", retx);
                return TcpAccept::NoAck;
            }
            crate::kprintln!(
                "[net] TCP retransmit {}/{}: SYN/ACK seq {:#010x} sent again after {} ms with no ACK",
                retx, TCP_MAX_RETX, iss, rto_ms
            );
            rto_ms = rto_ms.saturating_mul(2);
            rto_at = tcp_rto_deadline(rto_ms);
            quiet.poke(QUIET_MS);
        }
        // Nobody has dialed and the window is over. Reported as the wait it was,
        // not as a failure of the listener: no SYN is a statement about the peer.
        if !syn_seen && ((listen_until != 0 && crate::timer::cycles() >= listen_until) || (listen_until == 0 && quiet_over(&mut quiet))) {
            crate::kprintln!(
                "[net] TCP listen: no SYN arrived on port {} within the window, state LISTEN",
                port
            );
            return TcpAccept::NoSyn;
        }
        // A handshake in flight with a dead timer still has to end somewhere.
        if syn_seen && rto_at == 0 && quiet_over(&mut quiet) {
            crate::kprintln!("[net] TCP listen: no ACK for our SYN/ACK, state SYN_RECEIVED");
            return TcpAccept::NoAck;
        }
    }
}

/// Accept ONE inbound TCP connection on `port`, then close it from this end.
///
/// The first thing this stack does that it did not start. Every connection until
/// now was one this kernel dialed; a peer could not reach the guest at all, which
/// is the half of TCP a server is made of.
///
/// Returns true only if the handshake actually completed. The close is reported
/// on its own line and does not change that verdict, for the same reason as in
/// `net_tcp_data`: a connection that was accepted and then shut down badly is a
/// different defect from one that was never accepted.
pub fn net_tcp_listen(port: u16, wait_ms: u64) -> bool {
    // SAFETY: exclusive kernel-context access to the device + rings/buffers.
    unsafe {
        // FIRST, before anything that puts a frame on the wire: `tcp_ready` may
        // ARP for the gateway, and that ARP is the only announcement a peer gets
        // that this end is about to listen. Everything from here on is fair game
        // for a caller that reacts to it.
        let cur = used_idx(addr_of!(NET_RX_USED.idx));
        let base = match tcp_ready("tcp listen") {
            Some(b) => b,
            None => return false,
        };
        if port == 0 {
            crate::kprintln!("[net] tcp listen: port must be 1..=65535");
            return false;
        }
        match tcp_accept(base, port, 0x00fa_ce00, wait_ms, cur) {
            TcpAccept::Established { peer_ip, peer_port, our_seq, our_ack, cur } => {
                crate::kprintln!(
                    "[net] TCP inbound connection ACCEPTED on port {} from {}.{}.{}.{}:{}",
                    port, peer_ip[0], peer_ip[1], peer_ip[2], peer_ip[3], peer_port
                );
                // Ended rather than abandoned — 2.754's rule, and it applies to a
                // connection somebody else opened just as much as to one we did.
                match tcp_close(base, &peer_ip, port, peer_port, our_seq, our_ack, cur, false) {
                    TcpClose::Done => {}
                    TcpClose::FinWait2 => {
                        crate::kprintln!("[net] tcp listen: closed this end; the caller did not")
                    }
                    TcpClose::FinWait1 | TcpClose::NotSent => {
                        crate::kprintln!("[net] tcp listen: the connection did NOT close cleanly")
                    }
                }
                true
            }
            TcpAccept::NoSyn | TcpAccept::NoAck => false,
        }
    }
}

/// The bytes of the reply currently awaiting an ACK, kept so a retransmission can
/// resend the SAME bytes at the SAME sequence number (design §4(e)).
///
/// This buffer exists because an echo cannot be resent from the frame it arrived
/// in: that descriptor goes back to the device the instant the `RxSlot` guard
/// drops (2.760), so by the time an RTO fires those bytes are somewhere the
/// device may already have refilled. A retransmission reading them from there
/// would resend whatever landed since — the same sequence number carrying
/// different bytes, which is worse than not resending at all.
///
/// One reply is outstanding at a time, so one buffer is enough: this is a strict
/// request/response service and the `unacked` slot below holds at most one entry.
const TCP_ECHO_CAP: usize = TCP_MAX_PAYLOAD;
static mut TCP_ECHO_BUF: [u8; TCP_ECHO_CAP] = [0; TCP_ECHO_CAP];

/// ONE out-of-order run of bytes, held until the hole in front of it closes
/// (2.766, patch note M1). Not a reassembly queue: one hole covers reordering,
/// which is what this rig can produce and `scripts/reorder-probe-2766.sh` does
/// produce; N holes would be code with no falsifier behind it.
///
/// Capped at `TCP_ECHO_CAP` because the echo path already refuses to echo more
/// than that — holding more would buy latency and no delivery. The `(seq, len)`
/// that says what is in here lives in the serve loop beside `unacked`, so it is
/// re-armed per connection: a hold carried across connections would deliver
/// caller 1's stranded bytes into caller 2's stream.
static mut TCP_OOO_BUF: [u8; TCP_ECHO_CAP] = [0; TCP_ECHO_CAP];

/// Accept ONE inbound TCP connection on `port` and then STAY on it, echoing every
/// segment the caller sends until it FINs or the window closes — then close from
/// this end.
///
/// This is the join of two halves that had never met. `net_tcp_listen` accepts and
/// falls straight into `tcp_close`: the accepted connection's lifetime is zero
/// data segments. `net_tcp_data` converses, but as the DIALLING side and for
/// exactly one reply. So a connection this guest did not start has never carried a
/// conversation, and that — not the echo — is what this function is for.
///
/// Echo is the service body because it is the smallest server whose answer is
/// DERIVABLE from the question, so a test asserts the reply byte-for-byte instead
/// of asserting that something came back.
///
/// A new verb rather than a changed one: `net tcp listen` is suite 678 and green.
/// Changing the behaviour behind a green suite's command converts a regression
/// check into a rename check.
///
/// Returns true if the connection carried at least one exchange. The close is
/// reported on its own line and does not change that verdict — the same split as
/// `net_tcp_listen` and `net_tcp_data`, because a conversation that happened and
/// then shut down badly is a different defect from one that never happened.
pub fn net_tcp_serve(port: u16, wait_ms: u64, conns: u32) -> bool {
    net_tcp_serve_with(port, wait_ms, conns, None)
}

/// The reply a `net_tcp_serve_with` handler builds for each in-order run of bytes (mesh Phase 0, architect
/// review "minimal TCP 4401 hook"). It gets the received bytes AFTER the out-of-order hold, appends its reply
/// (at most `TCP_MAX_PAYLOAD` bytes, one segment) and returns false to close from this end after that reply.
pub type TcpHandler<'a> = &'a mut dyn FnMut(&[u8], &mut alloc::vec::Vec<u8>) -> bool;

/// `net_tcp_serve` with the echo step replaced by `handler`. `None` IS the echo, byte for byte: the bytes are
/// already in `TCP_ECHO_BUF` and are sent from there, exactly as before (suites tcp-serve, tcp-serve2, tcp-ooo).
pub fn net_tcp_serve_with(port: u16, wait_ms: u64, conns: u32, mut handler: Option<TcpHandler>) -> bool { #[cfg(feature = "pc")] let _m4401 = MeshServeGuard::enter(port);
    // SAFETY: exclusive kernel-context access to the device + rings/buffers.
    unsafe {
        // The cursor is taken BEFORE anything that can put a frame on the wire,
        // for the reason spelled out in `tcp_accept`'s header: `tcp_ready` may ARP
        // for the gateway, that ARP is the peer's cue to dial, and a cursor read
        // after it starts PAST the SYN it provoked. Measured in 2.759, not feared:
        // 4.0 s (waiting for the caller's retransmitted SYN) versus 115 ms.
        let cur0 = used_idx(addr_of!(NET_RX_USED.idx));
        let base = match tcp_ready("tcp serve") {
            Some(b) => b,
            None => return false,
        };
        if port == 0 {
            crate::kprintln!("[net] tcp serve: port must be 1..=65535");
            return false;
        }

        // CARRIED across connections and never re-read. This is the milestone:
        // every accept after the first is handed a ring POSITION, so the second
        // caller is looked for from where the first one's close stopped reading
        // rather than from `NET_RX_USED.idx` as it happens to stand now. Re-reading
        // the cursor at a new site is the 2.41/2.759 bug, and this stack does not
        // get to reintroduce it. (Honest scope, docs/patch-2.764-serve-loop.md §4:
        // caller 2's first SYN is eaten inside the close either way, so what this
        // buys is the narrow race where the SYN lands after the close finished —
        // worth the tuple, worth ~1 s of latency, NOT a pass/fail suite 681 sees.)
        let mut cur = cur0;
        let mut served = 0u32;
        let mut ex_total = 0u32;
        let mut bytes_total = 0usize;

        for n in 0..conns {
            // Said out loud BEFORE the wait, not after it: a connection whose SYN
            // was eaten inside the previous close is then visibly WAITING here for
            // the retransmission, instead of ambiguously hung (design §5).
            crate::kprintln!(
                "[net] serve: waiting for connection {}/{} on port {}",
                n + 1, conns, port
            );
            // A NEW ISS per connection (design §4). Back-to-back connections on the
            // same port pair sharing one ISS make a stale segment from the previous
            // connection indistinguishable from a live one.
            let (peer_ip, peer_port, mut our_seq, mut our_ack) = match tcp_accept(
                base,
                port,
                0x00fa_ce00u32.wrapping_add(n << 16),
                wait_ms,
                cur,
            ) {
                TcpAccept::Established { peer_ip, peer_port, our_seq, our_ack, cur: c } => {
                    cur = c;
                    (peer_ip, peer_port, our_seq, our_ack)
                }
                // Finding C: BREAK, do not return. The summary below is what names
                // how many connections actually landed, and a `return` here makes a
                // caller that never arrived look like a loop that never ran.
                TcpAccept::NoSyn | TcpAccept::NoAck => break,
            };
            served += 1;
            crate::kprintln!(
                "[net] TCP inbound connection ACCEPTED on port {} from {}.{}.{}.{}:{}",
                port, peer_ip[0], peer_ip[1], peer_ip[2], peer_ip[3], peer_port
            );

            // RE-ARMED per connection (design §4). `wait_ms` bounds "how long will
            // you wait for a caller" and then "how long will you talk to it"
            // separately, because a window that carried its REMAINDER into the next
            // connection would be shortest exactly when the previous caller talked
            // longest. (§4 again: suite 681 finishes in ~2 s and cannot see this.)
            let serve_until = tcp_rto_deadline(wait_ms);

            // All per-connection, all reset here: an exchange count that carried
            // over would make two connections read as one long one, which is the
            // exact thing this milestone claims to have stopped doing.
            let mut exchanges = 0u32;
            let mut echoed_total = 0usize;
            let mut peer_fin = false;
            let mut quiet = Wait::new(QUIET_MS);

            // The reply awaiting an ACK: (its sequence number, its length). Its
            // bytes are in TCP_ECHO_BUF, and there is only ever one — a second
            // request cannot be served before the first reply is built, so the
            // buffer and this slot are written in the same breath and cleared in the
            // same breath. A stale one carried into connection 2 would retransmit
            // connection 1's echo into a stranger's stream.
            let mut unacked: Option<(u32, usize)> = None;
            // The one held out-of-order run: (its sequence number, its length), its
            // bytes in TCP_OOO_BUF. Declared HERE, beside `unacked` and inside the
            // per-connection block, not beside `cur` above — `cur` is carried across
            // connections on purpose and a hold that did the same would hand
            // connection 2 the bytes connection 1 never managed to deliver.
            let mut ooo: Option<(u32, usize)> = None;
            let mut rto_ms = TCP_RTO_MS;
            let mut rto_at = 0u64;
            let mut retx = 0u32;
            let mut rst = false;

            loop {
                if used_idx(addr_of!(NET_RX_USED.idx)) != cur {
                    let uring = addr_of!(NET_RX_USED.ring) as *const UsedElem;
                    let elem = read_volatile(uring.add((cur as usize) % QSZ));
                    cur = cur.wrapping_add(1);
                    RX_RAW_COUNT += 1;
                    // 2.760's guard, and THIS is the call site where it is load-bearing
                    // rather than prudent: the serve loop is the first path in this
                    // kernel that consumes more than the 8 descriptors the pool starts
                    // with, so a missing recycle here is not a latent leak — it is a
                    // listener that goes deaf at frame 9, mid-conversation, every time.
                    let _slot = RxSlot(elem.id);
                    let fr = rx_bytes(&elem);
                    let s = match parse_tcp(fr) {
                        Some(s) => s,
                        None => continue,
                    };
                    // This connection only, and since 2.769 step (c) that means the
                    // full 4-tuple. Our own outbound conversations and anybody else's
                    // still run through the same ring — and a host that never
                    // handshook is not this caller merely because it borrowed the
                    // port pair. Silent on purpose: `tcp_accept` prints the ignored
                    // line once for the connection, and this loop reads every frame
                    // on the link for the whole serve window.
                    if s.dport != port || s.sport != peer_port || s.src != peer_ip {
                        continue;
                    }
                    RX_COUNT += 1;
                    quiet.poke(QUIET_MS); // this connection's own segment: only these restart it
                    if s.flags & 0x04 != 0 {
                        crate::kprintln!(
                            "[net] TCP RST from {}.{}.{}.{}:{} after {} exchange(s) — the caller aborted",
                            peer_ip[0], peer_ip[1], peer_ip[2], peer_ip[3], peer_port, exchanges
                        );
                        // Finding B. END THIS CONNECTION, not the command. A `return`
                        // here would skip the end-of-serve summary entirely, so the
                        // suite would report a missing `serve: N connection(s) served`
                        // — which reads as "the loop never ran" when what happened is
                        // "caller 1 aborted". Two different defects, one symptom, and
                        // that is the failure mode this chain keeps paying for.
                        rst = true;
                        break;
                    }
                    // Their ACK retires the outstanding reply, and with it the timer.
                    if let Some((seq, len)) = unacked {
                        if s.flags & 0x10 != 0 && seq_ge(s.ack, seq.wrapping_add(len as u32)) {
                            unacked = None;
                            rto_at = 0;
                            rto_ms = TCP_RTO_MS;
                            retx = 0;
                        }
                    }
                    if s.dlen > 0 {
                        let end = s.seq.wrapping_add(s.dlen as u32);
                        if !seq_ge(our_ack, s.seq) {
                            // A GAP. These bytes begin past what we have acknowledged,
                            // so something before them is not here yet. The ACK goes
                            // out FIRST and unchanged — still `our_ack`, the cumulative
                            // point, never the held run's end (hazard 4). Telling the
                            // peer we have bytes we cannot yet deliver in order is the
                            // one thing worse than dropping them.
                            send_tcp_segment(base, &peer_ip, port, peer_port, our_seq, our_ack, 0x10, &[]);
                            // 2.766: and THEN we keep them. Measured cost of not
                            // keeping them (design §2): the seven bytes were on our own
                            // wire at 0.830s, we threw them away, and the request came
                            // back whole 2.19 s later on the PEER's retransmission timer
                            // — a timer this stack cannot see, tune or bound.
                            let (off, hseq) = match ooo {
                                // The new run continues the held one: extend, keeping
                                // the held run's sequence number as the start.
                                Some((oseq, olen)) if s.seq == oseq.wrapping_add(olen as u32) => {
                                    (olen, oseq)
                                }
                                // Anything else REPLACES (design §3). Merging two
                                // disjoint runs is the general reassembly queue this
                                // milestone declined to build; a second `(seq, len)`
                                // would be code no falsifier in this rig can reach.
                                _ => (0usize, s.seq),
                            };
                            if off + s.dlen <= TCP_ECHO_CAP {
                                let dst = addr_of_mut!(TCP_OOO_BUF) as *mut u8;
                                for i in 0..s.dlen {
                                    *dst.add(off + i) = fr[s.doff + i];
                                }
                                ooo = Some((hseq, off + s.dlen));
                                crate::kprintln!(
                                    "[net] serve: out-of-order {} byte(s) at seq {:#010x} HELD, ack {:#010x} repeated",
                                    s.dlen, s.seq, our_ack
                                );
                            } else {
                                // Too big to hold: behave exactly as the kernel did
                                // before this patch, and say so rather than truncating.
                                crate::kprintln!(
                                    "[net] serve: out-of-order {} byte(s) at seq {:#010x} dropped — past the {}-byte hold",
                                    s.dlen, s.seq, TCP_ECHO_CAP
                                );
                            }
                        } else if seq_ge(our_ack, end) {
                            // HAZARD (c) — the genuinely new problem. Every path in
                            // this stack before this one read at most ONE data segment,
                            // so "have I already seen these bytes?" has never had to be
                            // asked. A segment whose last byte is at or behind our ack
                            // is bytes already served: it is RE-ACKED, because the peer
                            // resent it doubting we heard, and NOT echoed, because a
                            // doubled reply fails a byte-for-byte assertion
                            // INTERMITTENTLY — which this project has three times read
                            // as harness flake rather than as the accounting bug it is.
                            send_tcp_segment(base, &peer_ip, port, peer_port, our_seq, our_ack, 0x10, &[]);
                            crate::kprintln!(
                                "[net] serve: duplicate {} byte(s) at seq {:#010x} re-ACKed, not echoed (ack {:#010x})",
                                s.dlen, s.seq, our_ack
                            );
                        } else {
                            // Partially-seen segments are real: the new bytes start
                            // where our ack does, not where the segment does.
                            let skip = our_ack.wrapping_sub(s.seq) as usize;
                            let mut n = s.dlen - skip;
                            if n > TCP_ECHO_CAP {
                                our_ack = end;
                                send_tcp_segment(base, &peer_ip, port, peer_port, our_seq, our_ack, 0x10, &[]);
                                crate::kprintln!(
                                    "[net] serve: {} byte(s) ACKed but NOT echoed — past the {}-byte echo cap",
                                    n, TCP_ECHO_CAP
                                );
                            } else {
                                let dst = addr_of_mut!(TCP_ECHO_BUF) as *mut u8;
                                for i in 0..n {
                                    *dst.add(i) = fr[s.doff + skip + i];
                                }
                                our_ack = end;
                                // THE DRAIN (2.766, patch note M4). Here, between the
                                // ack advancing and the echo being built — not after
                                // the send — because building the echo first is
                                // precisely the measured defect: one request came back
                                // as `exchange 3` (6 bytes) and `exchange 4` (7 bytes),
                                // so the guest reported 5 exchanges for 4 requests and
                                // tcp-serve-test.sh:156 asserts that count.
                                if let Some((oseq, olen)) = ooo {
                                    let oend = oseq.wrapping_add(olen as u32);
                                    if seq_ge(our_ack, oend) {
                                        // Hazard 3: the peer said it again and its
                                        // retransmission covered what we were holding
                                        // (design §2 measured exactly this — 13 bytes
                                        // covering both halves). Stale, so DISCARD; a
                                        // held run delivered after its bytes have
                                        // already been served is a doubled echo.
                                        ooo = None;
                                        crate::kprintln!(
                                            "[net] serve: held run at seq {:#010x} discarded — already covered up to ack {:#010x}",
                                            oseq, our_ack
                                        );
                                    } else if seq_ge(our_ack, oseq) {
                                        // The hole is closed. The held run starts at or
                                        // before where we now are, so the new bytes
                                        // begin `our_ack - oseq` into it — the same
                                        // overlap arithmetic as `skip` above, which
                                        // design §2 (d) measured to be already right.
                                        let oskip = our_ack.wrapping_sub(oseq) as usize;
                                        let add = olen - oskip;
                                        if n + add <= TCP_ECHO_CAP {
                                            let dst = addr_of_mut!(TCP_ECHO_BUF) as *mut u8;
                                            let src = addr_of!(TCP_OOO_BUF) as *const u8;
                                            for i in 0..add {
                                                *dst.add(n + i) = *src.add(oskip + i);
                                            }
                                            n += add;
                                            our_ack = oend;
                                            // Hazard 1, cleared in the SAME breath as
                                            // the copy: a hold left set is appended
                                            // again to the next in-order segment, and a
                                            // doubled reply fails byte-for-byte
                                            // assertions INTERMITTENTLY — the failure
                                            // this project has three times misread as
                                            // harness flake.
                                            ooo = None;
                                            crate::kprintln!(
                                                "[net] serve: hole closed — {} held byte(s) from seq {:#010x} delivered in order",
                                                add, oseq
                                            );
                                        } else {
                                            // Dropped, never truncated: advancing
                                            // `our_ack` past bytes we did not echo
                                            // would lie about the stream, and the peer
                                            // already knows how to recover from a stall.
                                            ooo = None;
                                            crate::kprintln!(
                                                "[net] serve: held run at seq {:#010x} dropped — {} + {} byte(s) past the {}-byte echo cap",
                                                oseq, n, add, TCP_ECHO_CAP
                                            );
                                        }
                                    }
                                    // else: still a gap between here and the hold. Keep
                                    // holding; the ACK already told the peer where we
                                    // are.
                                }
                                // The handler hook (mesh Phase 0). With no handler this block
                                // does nothing and the echo below is unchanged.
                                let mut close_after = false;
                                if let Some(h) = handler.as_deref_mut() {
                                    // F6 (docs/design-f6-handshake-resend.md): acknowledge the bytes
                                    // BEFORE the handler runs. A handler (the mesh handshake) can take
                                    // longer than the peer's 300 ms RTO, and with the reply as the only
                                    // ACK the peer resent its message every time. Handler paths only:
                                    // the echo below keeps its one-segment-per-exchange shape.
                                    send_tcp_segment(base, &peer_ip, port, peer_port, our_seq, our_ack, 0x10, &[]);
                                    let input = core::slice::from_raw_parts(addr_of!(TCP_ECHO_BUF) as *const u8, n).to_vec();
                                    let mut out = alloc::vec::Vec::new();
                                    close_after = !h(&input, &mut out);
                                    if out.len() > TCP_ECHO_CAP {
                                        crate::kprintln!(
                                            "[net] serve: handler reply of {} byte(s) is past the {}-byte cap, not sent; closing",
                                            out.len(), TCP_ECHO_CAP
                                        );
                                        out.clear();
                                        close_after = true;
                                    }
                                    let dst = addr_of_mut!(TCP_ECHO_BUF) as *mut u8;
                                    for (i, &b) in out.iter().enumerate() {
                                        *dst.add(i) = b;
                                    }
                                    n = out.len();
                                    if n == 0 {
                                        // Nothing to say: their bytes were acknowledged above; carry on
                                        // (or close).
                                        exchanges += 1;
                                        if close_after {
                                            break;
                                        }
                                        continue;
                                    }
                                }
                                let body =
                                    core::slice::from_raw_parts(addr_of!(TCP_ECHO_BUF) as *const u8, n);
                                // PSH|ACK: the echo IS the acknowledgement. One segment
                                // per exchange, not an ACK followed by data — the suite
                                // reads the pcap, and two frames where one belongs is a
                                // conversation that no longer looks like what it is.
                                if send_tcp_segment(base, &peer_ip, port, peer_port, our_seq, our_ack, 0x18, body)
                                    == 0
                                {
                                    crate::kprintln!(
                                        "[net] serve: could not build the echo for exchange {}",
                                        exchanges + 1
                                    );
                                    break;
                                }
                                exchanges += 1;
                                echoed_total += n;
                                crate::kprintln!(
                                    "[net] serve: exchange {}, {} byte(s) echoed (seq {:#010x} ack {:#010x})",
                                    exchanges, n, our_seq, our_ack
                                );
                                unacked = Some((our_seq, n));
                                our_seq = our_seq.wrapping_add(n as u32);
                                rto_ms = TCP_RTO_MS;
                                rto_at = tcp_rto_deadline(rto_ms);
                                retx = 0;
                                if close_after {
                                    // The handler is done: close from this end now. The
                                    // reply goes out ahead of our FIN in sequence order.
                                    break;
                                }
                            }
                        }
                    }
                    if !peer_fin && s.flags & 0x01 != 0 {
                        // Their FIN occupies one sequence number of its own, on top of
                        // any payload it carried (already counted above). The caller
                        // went first, so our own close runs CLOSE_WAIT -> LAST_ACK.
                        peer_fin = true;
                        our_ack = our_ack.wrapping_add(1);
                        send_tcp_segment(base, &peer_ip, port, peer_port, our_seq, our_ack, 0x10, &[]);
                        crate::kprintln!(
                            "[net] TCP caller sent FIN after {} exchange(s), ACKed — state CLOSE_WAIT",
                            exchanges
                        );
                        break;
                    }
                    continue;
                }
                // Reply retransmission — hazard (e). The SAME bytes at the SAME seq: a
                // reply resent at a new sequence number is a second, different segment,
                // and the peer stalls forever on the gap where the first one was. This
                // is also what rescues an exchange whose echo was lost: the peer will
                // resend its request, that request is a DUPLICATE and must not be
                // echoed again, so the only thing that can complete the exchange is
                // this timer.
                if let Some((seq, len)) = unacked {
                    if rto_at != 0 && crate::timer::cycles() >= rto_at {
                        if retx >= TCP_MAX_RETX {
                            crate::kprintln!(
                                "[net] serve: echo seq {:#010x} unacknowledged after {} retransmissions — the caller is gone",
                                seq, retx
                            );
                            break;
                        }
                        retx += 1;
                        let body =
                            core::slice::from_raw_parts(addr_of!(TCP_ECHO_BUF) as *const u8, len);
                        send_tcp_segment(base, &peer_ip, port, peer_port, seq, our_ack, 0x18, body);
                        crate::kprintln!(
                            "[net] TCP retransmit {}/{}: echo of {} byte(s), seq {:#010x} sent again after {} ms with no ACK",
                            retx, TCP_MAX_RETX, len, seq, rto_ms
                        );
                        rto_ms = rto_ms.saturating_mul(2);
                        rto_at = tcp_rto_deadline(rto_ms);
                        quiet.poke(QUIET_MS);
                    }
                }
                if (serve_until != 0 && crate::timer::cycles() >= serve_until) || quiet_over(&mut quiet) {
                    if exchanges == 0 {
                        crate::kprintln!(
                            "[net] serve: the caller connected but sent nothing before the window closed"
                        );
                    } else if unacked.is_some() {
                        crate::kprintln!(
                            "[net] serve: the window closed with a reply still unacknowledged after {} exchange(s)",
                            exchanges
                        );
                    } else {
                        // The 8-descriptor signature, named so it cannot be mistaken
                        // for a slow caller: served some, then heard nothing more and
                        // was never hung up on. If the RX pool were not being recycled
                        // this is exactly the line that would print.
                        crate::kprintln!(
                            "[net] serve: RX starved — {} exchange(s) served, then nothing arrived and the caller never FINed",
                            exchanges
                        );
                    }
                    break;
                }
            }
            crate::kprintln!(
                "[net] serve: {} exchange(s) on one connection, {} byte(s) echoed to {}.{}.{}.{}:{}",
                exchanges, echoed_total,
                peer_ip[0], peer_ip[1], peer_ip[2], peer_ip[3], peer_port
            );
            ex_total += exchanges;
            bytes_total += echoed_total;
            // Ended rather than abandoned — 2.754's rule. `peer_fin` picks the path:
            // CLOSE_WAIT -> LAST_ACK when the caller hung up first (the expected one
            // here), FIN_WAIT_1 -> FIN_WAIT_2 -> TIME_WAIT when the window closed on
            // a caller that was still holding the line. Skipped after an RST: the
            // connection is already gone, and a FIN into a reset connection earns
            // another RST rather than a close.
            if !rst {
                let (r, c) = tcp_close_cur(base, &peer_ip, port, peer_port, our_seq, our_ack, cur, peer_fin);
                cur = c;
                match r {
                    TcpClose::Done => {}
                    TcpClose::FinWait2 => {
                        crate::kprintln!("[net] tcp serve: closed this end; the caller did not")
                    }
                    TcpClose::FinWait1 | TcpClose::NotSent => {
                        crate::kprintln!("[net] tcp serve: the connection did NOT close cleanly")
                    }
                }
            }
        }

        crate::kprintln!(
            "[net] serve: {} connection(s) served on port {}, {} exchange(s), {} byte(s) echoed",
            served, port, ex_total, bytes_total
        );
        ex_total > 0
    }
}

/// `net tcp sink <port> [secs]` — the INGRESS half, and a NEW verb beside
/// `serve` rather than a flag on it (the 2.762 rule): `serve` is green suites
/// 680/681, and a listener that stops echoing is a rewrite of what they assert,
/// not a regression check.
///
/// What this buys that no path in this stack has ever had: inbound bytes
/// ACCEPTED AND COUNTED with no reply built. 3.487 measured why that matters —
/// the only inbound verb ECHOES, and echo throughput is not ingest throughput;
/// a rate read off a path that must build a reply per segment measures the
/// reply builder.
///
/// Deliberately NOT here: `serve`'s one-hole out-of-order hold (TCP_OOO_BUF).
/// A sink re-ACKs its cumulative point and counts only what arrives IN ORDER,
/// so a gap makes its number too SMALL, never too large — the number it prints
/// is a floor on what was ingested, which is the only direction a throughput
/// claim may err in.
pub fn net_tcp_sink(port: u16, wait_ms: u64) -> bool {
    // SAFETY: exclusive kernel-context access to the device + rings/buffers.
    unsafe {
        // Cursor BEFORE anything that can ARP (tcp_accept's header, measured in
        // 2.759): the ARP is the peer's cue to dial, so a cursor read after it
        // starts PAST the SYN it provoked.
        let cur0 = used_idx(addr_of!(NET_RX_USED.idx));
        let base = match tcp_ready("tcp sink") {
            Some(b) => b,
            None => return false,
        };
        if port == 0 {
            crate::kprintln!("[net] tcp sink: port must be 1..=65535");
            return false;
        }
        let mut cur = cur0;
        crate::kprintln!("[net] sink: waiting for a connection on port {}", port);
        // Its own ISS space, disjoint from `serve`'s 0x00face00 family, so a
        // stale segment from a previous serve on the same port pair cannot be
        // mistaken for this connection's.
        let (peer_ip, peer_port, our_seq, mut our_ack) =
            match tcp_accept(base, port, 0x00fa_5e00u32, wait_ms, cur) {
                TcpAccept::Established { peer_ip, peer_port, our_seq, our_ack, cur: c } => {
                    cur = c;
                    (peer_ip, peer_port, our_seq, our_ack)
                }
                TcpAccept::NoSyn | TcpAccept::NoAck => {
                    crate::kprintln!(
                        "[net] sink: nobody completed a handshake on port {} before the window closed",
                        port
                    );
                    return false;
                }
            };
        crate::kprintln!(
            "[net] TCP inbound connection ACCEPTED on port {} from {}.{}.{}.{}:{} — SINKING, not echoing",
            port, peer_ip[0], peer_ip[1], peer_ip[2], peer_ip[3], peer_port
        );

        let sink_until = tcp_rto_deadline(wait_ms);
        // The clock starts at ESTABLISHED, not at the command: waiting for a
        // caller is not ingest time, and folding it in would understate the rate
        // by whatever the peer's dial cost happened to be.
        let t0 = crate::timer::cycles();
        let mut sunk = 0usize;
        let mut segs = 0u32;
        let mut dups = 0u32;
        let mut gaps = 0u32;
        let mut peer_fin = false;
        let mut rst = false;
        let mut quiet = Wait::new(QUIET_MS);
        let mut t_end = t0;

        loop {
            if used_idx(addr_of!(NET_RX_USED.idx)) != cur {
                let uring = addr_of!(NET_RX_USED.ring) as *const UsedElem;
                let elem = read_volatile(uring.add((cur as usize) % QSZ));
                cur = cur.wrapping_add(1);
                RX_RAW_COUNT += 1;
                // 2.760's recycle, load-bearing here for the same reason as in
                // `serve`: a bulk sink consumes far more than the 8 descriptors
                // the pool starts with, so a missing recycle is a listener that
                // goes deaf mid-stream rather than a latent leak.
                let _slot = RxSlot(elem.id);
                let fr = rx_bytes(&elem);
                let s = match parse_tcp(fr) {
                    Some(s) => s,
                    None => {
                        // Escape (A). Counted, not classified: ARP / malformed /
                        // short all arrive here as one `None` (3.520).
                        RX_UNPARSED += 1;
                        continue;
                    }
                };
                // The full 4-tuple (2.769 step (c)). Silent on purpose: this loop
                // reads every frame on the link for the whole sink window.
                if s.dport != port || s.sport != peer_port || s.src != peer_ip {
                    // Escape (B): parsed TCP, addressed to someone else.
                    RX_OFFTUPLE += 1;
                    continue;
                }
                RX_COUNT += 1;
                quiet.poke(QUIET_MS); // this connection's own segment: only these restart it
                if s.flags & 0x04 != 0 {
                    crate::kprintln!(
                        "[net] TCP RST from {}.{}.{}.{}:{} after {} byte(s) sunk — the caller aborted",
                        peer_ip[0], peer_ip[1], peer_ip[2], peer_ip[3], peer_port, sunk
                    );
                    rst = true;
                    break;
                }
                if s.dlen > 0 {
                    let end = s.seq.wrapping_add(s.dlen as u32);
                    if !seq_ge(our_ack, s.seq) {
                        // A GAP: these bytes begin past our cumulative point. The
                        // ACK repeats `our_ack` UNCHANGED — telling the peer we
                        // hold bytes we have not accounted for is the one error
                        // worse than dropping them — and they are NOT counted.
                        gaps += 1;
                        // 3.491 discriminator (observability only): the ack value
                        // AT THE HAND-OFF, so the guest's own sequence can be set
                        // against the pcap. M-A vs M-B, nothing else changed.
                        crate::kprintln!("[sink] ack-out {:08x} gap", our_ack);
                        send_tcp_segment(base, &peer_ip, port, peer_port, our_seq, our_ack, 0x10, &[]);
                    } else if seq_ge(our_ack, end) {
                        // Already sunk. RE-ACKed because the peer resent doubting
                        // us, and NOT counted twice — double-counting a
                        // retransmission is exactly how a throughput number
                        // flatters itself.
                        dups += 1;
                        crate::kprintln!("[sink] ack-out {:08x} dup", our_ack);
                        send_tcp_segment(base, &peer_ip, port, peer_port, our_seq, our_ack, 0x10, &[]);
                    } else {
                        // Partially-seen segments are real: the new bytes start
                        // where our ack does, not where the segment does.
                        let skip = our_ack.wrapping_sub(s.seq) as usize;
                        sunk += s.dlen - skip;
                        our_ack = end;
                        segs += 1;
                        t_end = crate::timer::cycles();
                        // A BARE ACK, never PSH|ACK with a body. That absence IS
                        // the verb: `serve` answers 0x18 with the caller's own
                        // bytes, and the probe grades any echoed byte as
                        // SINK-ECHOES precisely so this cannot drift back into
                        // being `serve` with a different name.
                        //
                        // 3.598: this ACK is NOT announced per segment any more.
                        // The line that used to stand here cost ~238,800
                        // synchronous framebuffer word ops per 512 B segment
                        // (3.595's count, 3.597's 18.6x measurement) — the send
                        // below is ~15 words. The discriminator is not lost, it
                        // is DEFERRED: the final ack and the advance count are
                        // printed ONCE beside the account below. dup/gap keep
                        // their per-occurrence lines on purpose — they are the
                        // rare arm (1-14 per run against 60-211 advances) and
                        // they are what a reader is diffing when a run goes odd.
                        send_tcp_segment(base, &peer_ip, port, peer_port, our_seq, our_ack, 0x10, &[]);
                    }
                }
                if !peer_fin && s.flags & 0x01 != 0 {
                    // Their FIN occupies one sequence number of its own, on top of
                    // any payload it carried (already counted above).
                    peer_fin = true;
                    our_ack = our_ack.wrapping_add(1);
                    crate::kprintln!("[sink] ack-out {:08x} fin", our_ack);
                    send_tcp_segment(base, &peer_ip, port, peer_port, our_seq, our_ack, 0x10, &[]);
                    crate::kprintln!(
                        "[net] TCP caller sent FIN after {} byte(s) sunk, ACKed — state CLOSE_WAIT",
                        sunk
                    );
                    break;
                }
                continue;
            }
            // No retransmission timer, because a sink never has an outstanding
            // segment of its own to retransmit: every frame it sends is a bare
            // ACK carrying no sequence space.
            if (sink_until != 0 && crate::timer::cycles() >= sink_until) || quiet_over(&mut quiet) {
                crate::kprintln!(
                    "[net] sink: the window closed with {} byte(s) sunk and no FIN from the caller",
                    sunk
                );
                break;
            }
        }

        // Elapsed is measured to the LAST COUNTED BYTE, not to the end of the
        // window: a 20 s window that finished ingesting at 3 s would otherwise
        // report a rate 6.7x below what the path actually did. Both numbers are
        // printed so the reader can see which one a rate was taken over.
        let hz = crate::timer::hz().max(1);
        let ms = t_end.wrapping_sub(t0).saturating_mul(1000) / hz;
        let win_ms = crate::timer::cycles().wrapping_sub(t0).saturating_mul(1000) / hz;
        // 3.598: the per-segment `ack-out ... adv` line, printed ONCE. Same two
        // facts it used to carry (the count of advancing ACKs, and the ack value
        // at the last hand-off) at O(1) console cost instead of O(segments).
        crate::kprintln!("[sink] ack-out {:08x} adv x{}", our_ack, segs);
        crate::kprintln!(
            "[net] sink: {} byte(s) sunk in {} segment(s) over {} ms (window {} ms; {} dup, {} gap) — nothing echoed",
            sunk, segs, ms, win_ms, dups, gaps
        );
        if ms > 0 {
            crate::kprintln!(
                "[net] sink: rate {} bytes/s",
                (sunk as u64).saturating_mul(1000) / ms
            );
        }
        if !rst {
            let (r, c) = tcp_close_cur(base, &peer_ip, port, peer_port, our_seq, our_ack, cur, peer_fin);
            cur = c;
            let _ = cur;
            match r {
                TcpClose::Done => {}
                TcpClose::FinWait2 => {
                    crate::kprintln!("[net] tcp sink: closed this end; the caller did not")
                }
                TcpClose::FinWait1 | TcpClose::NotSent => {
                    crate::kprintln!("[net] tcp sink: the connection did NOT close cleanly")
                }
            }
        }
        sunk > 0
    }
}

/// Where a reply is kept long enough to be printed. Small on purpose: this is a
/// request/response exchange, not a receive buffer, and a reply longer than this
/// is reported as truncated rather than silently cut.
const TCP_RX_CAP: usize = 256;
static mut TCP_RX_DATA: [u8; TCP_RX_CAP] = [0; TCP_RX_CAP];

/// The initial retransmission timeout, in milliseconds. Short on purpose: this
/// is a loopback-class link where a round trip is sub-millisecond, so 300 ms is
/// already two orders of magnitude of slack, and a timer long enough to be
/// "safe" is one no test can afford to wait for.
///
/// A real stack derives this from measured round-trip times (RFC 6298); this one
/// starts from a constant and doubles it on each attempt, which is the half of
/// that algorithm that matters when a segment is lost — back off, do not hammer.
const TCP_RTO_MS: u64 = 300;

/// How many times a segment is sent again before the send is declared failed.
/// Four attempts at 300/600/1200/2400 ms is 4.5 s of trying, after which the
/// honest answer is that the peer is gone rather than slow.
const TCP_MAX_RETX: u32 = 4;

/// Arm the retransmit timer: the CNTPCT value at which `ms` will have elapsed.
///
/// The counter is 64-bit and runs at tens of MHz, so it does not wrap inside any
/// uptime this kernel will ever see; a plain comparison against the returned
/// deadline is therefore safe. Returns 0 when the counter frequency is unknown,
/// which callers read as "no timer available" and fall back to their spin cap —
/// a stack that cannot tell the time must not retransmit blindly.
fn tcp_rto_deadline(ms: u64) -> u64 {
    let hz = crate::timer::hz();
    if hz == 0 {
        return 0;
    }
    crate::timer::cycles().wrapping_add(hz.saturating_mul(ms) / 1000)
}

/// The spin cap a wait falls back on when the counter rate is unknown (timer::deadline_us returns None): the old
/// 60,000,000 turns, which stood for a few seconds in a debug build under QEMU and well under one in release.
const SPIN_CAP_NO_CLOCK: u64 = 60_000_000;

/// A wait that stands for a time (architect's rule, ARCHITECT_REVIEWS 15 Nov, the DHCP clock review): the timer's
/// deadline_us and past (the driver engineer's time-waits), the spin cap only when there is no counter rate.
struct Wait {
    end: Option<u64>,
    turns: u64,
}

impl Wait {
    fn new(ms: u64) -> Wait {
        Wait { end: crate::timer::deadline_us(ms.saturating_mul(1000)), turns: 0 }
    }
    /// Count one turn of the loop; true once the time is over.
    fn over(&mut self) -> bool {
        self.turns = self.turns.wrapping_add(1);
        match self.end {
            Some(_) => crate::timer::past(self.end),
            None => self.turns > SPIN_CAP_NO_CLOCK,
        }
    }
    /// The turns so far (the stop hook is asked every 256).
    fn turns(&self) -> u64 {
        self.turns
    }
    /// A quiet wait heard from its peer (or sent again): its time starts over.
    fn poke(&mut self, ms: u64) {
        *self = Wait::new(ms);
    }
}

/// How long each request waits for its answer (a named time, not QEMU's speed).
const ARP_WAIT_MS: u64 = 3000;
const PING_WAIT_MS: u64 = 3000;
const DNS_WAIT_MS: u64 = 3000;
const SYN_WAIT_MS: u64 = 5000;
const CLOSE_WAIT_MS: u64 = 2000;
/// Last-resort broadcast DHCP timeout (ms); earlier unicast attempts wait 2 s each.
const DHCP_WAIT_MS: u64 = 2500;
/// A connection that hears nothing at all (no frame, no retransmit of ours) for this long is over, whatever window
/// its caller gave; before, the 60,000,000-turn cap stood for this and ended a release kernel's wait in under 1 s.
const QUIET_MS: u64 = 10_000;

/// A connection wait's quiet time ran out: says so, with the time (the wait ends right after).
fn quiet_over(q: &mut Wait) -> bool {
    if q.over() {
        crate::kprintln!("[net] TCP: nothing heard from the peer in {} s", QUIET_MS / 1000);
        return true;
    }
    false
}

/// Open a connection to `dst_ip`:`dst_port`, send `payload` on it, and read what
/// the peer sends back — the first thing this stack does on an ESTABLISHED
/// connection rather than merely reaching one.
///
/// The connection is then ACTIVELY CLOSED (`tcp_close`) rather than abandoned
/// when this returns.
///
/// Returns true only if the peer BOTH acknowledged our bytes and answered with
/// bytes of its own. An ACK alone proves the send arrived; it does not prove
/// this end can read a reply, and those are the two halves of a data path. The
/// close is reported on its own line and does not change that verdict: a round
/// trip that completed and then failed to shut down cleanly is a different
/// defect from one whose bytes never arrived, and collapsing them into one bool
/// would make the second unreadable.
pub fn net_tcp_data(dst_ip: [u8; 4], dst_port: u16, payload: &[u8]) -> bool {
    #[cfg(feature = "pc")]
    if crate::afrivpn::killswitch_blocks_egress(dst_ip, false, false) {
        return false;
    }
    // SAFETY: exclusive kernel-context access to the device + rings/buffers.
    unsafe {
        let base = match tcp_ready("tcp send") {
            Some(b) => b,
            None => return false,
        };
        if payload.is_empty() || payload.len() > TCP_MAX_PAYLOAD {
            crate::kprintln!(
                "[net] tcp send: payload must be 1..={} bytes (got {})",
                TCP_MAX_PAYLOAD, payload.len()
            );
            return false;
        }
        let src_port: u16 = 40002;
        // Bound once and passed by reference from here down, so the SYN, the
        // data segment, every retransmission and the FIN cannot disagree about
        // where the connection goes.
        let dst_ip = &dst_ip;
        let (mut our_seq, mut our_ack, mut cur) = match tcp_open(base, dst_ip, src_port, dst_port, 0x00c0_ffee) {
            TcpOpen::Established { our_seq, our_ack, cur } => (our_seq, our_ack, cur),
            TcpOpen::Refused => {
                crate::kprintln!("[net] tcp send: nothing is listening on port {}", dst_port);
                return false;
            }
            TcpOpen::NoReply => return false,
        };

        // PSH|ACK: hand the bytes up on arrival instead of sitting in the peer's
        // buffer waiting for more that will never come.
        if send_tcp_segment(base, dst_ip, src_port, dst_port, our_seq, our_ack, 0x18, payload) == 0 {
            crate::kprintln!("[net] tcp send: could not build the data segment");
            return false;
        }
        // The sequence number the payload occupies. Kept, because a retransmission
        // that invented a new one would be a second, different segment: the peer
        // would see a gap where the lost bytes were and stall forever waiting for
        // them. Sending the SAME bytes at the SAME place is the whole mechanism.
        let data_seq = our_seq;
        let want_ack = our_seq.wrapping_add(payload.len() as u32);
        crate::kprintln!(
            "[net] TCP data sent: {} bytes (seq {:#010x}, expecting ack {:#010x})",
            payload.len(), our_seq, want_ack
        );
        our_seq = want_ack;

        // Arm the retransmit timer the moment the segment is on the wire.
        let mut rto_ms = TCP_RTO_MS;
        let mut rto_at = tcp_rto_deadline(rto_ms);
        let mut retx = 0u32;

        let mut acked = false;
        let mut got = 0usize;
        let mut peer_fin = false;
        let mut quiet = Wait::new(QUIET_MS);
        loop {
            if used_idx(addr_of!(NET_RX_USED.idx)) != cur {
                let uring = addr_of!(NET_RX_USED.ring) as *const UsedElem;
                let elem = read_volatile(uring.add((cur as usize) % QSZ));
                cur = cur.wrapping_add(1);
                RX_RAW_COUNT += 1;
                let _slot = RxSlot(elem.id);
                let fr = rx_bytes(&elem);
                let s = match parse_tcp(fr) {
                    Some(s) => s,
                    None => continue,
                };
                if s.dport != src_port || s.sport != dst_port || s.src != *dst_ip {
                    continue;
                }
                RX_COUNT += 1;
                quiet.poke(QUIET_MS); // this connection's own segment: only these restart it
                if s.flags & 0x04 != 0 {
                    crate::kprintln!("[net] TCP RST from the peer mid-exchange");
                    return false;
                }
                if !acked && s.flags & 0x10 != 0 && seq_ge(s.ack, want_ack) {
                    acked = true;
                    crate::kprintln!(
                        "[net] TCP peer ACKed our {} bytes (their ack {:#010x})",
                        payload.len(), s.ack
                    );
                }
                if s.dlen > 0 {
                    let n = if s.dlen > TCP_RX_CAP { TCP_RX_CAP } else { s.dlen };
                    let dst = addr_of_mut!(TCP_RX_DATA) as *mut u8;
                    for i in 0..n {
                        *dst.add(i) = fr[s.doff + i];
                    }
                    // Acknowledge the whole segment, including the part we did
                    // not keep: the peer sent those bytes and they are consumed.
                    our_ack = s.seq.wrapping_add(s.dlen as u32);
                    got += s.dlen;
                    crate::kprint!("[net] TCP received {} bytes: \"", s.dlen);
                    let src = addr_of!(TCP_RX_DATA) as *const u8;
                    for i in 0..n {
                        let b = *src.add(i);
                        let c = if (0x20..0x7f).contains(&b) { b as char } else { '.' };
                        crate::kprint!("{}", c);
                    }
                    if n < s.dlen {
                        crate::kprintln!("\" (+{} more, not kept)", s.dlen - n);
                    } else {
                        crate::kprintln!("\"");
                    }
                    send_tcp_segment(base, dst_ip, src_port, dst_port, our_seq, our_ack, 0x10, &[]);
                    crate::kprintln!("[net] TCP ACK sent for their data (ack {:#010x})", our_ack);
                }
                if !peer_fin && s.flags & 0x01 != 0 {
                    // FIN occupies one sequence number of its own. The peer went
                    // first; our own close then runs the LAST_ACK path.
                    peer_fin = true;
                    our_ack = our_ack.wrapping_add(1);
                    send_tcp_segment(base, dst_ip, src_port, dst_port, our_seq, our_ack, 0x10, &[]);
                    crate::kprintln!("[net] TCP peer sent FIN (ACKed; closing this end next)");
                }
                if acked && got > 0 {
                    crate::kprintln!(
                        "[net] TCP data round-trip OK: {} bytes out, {} bytes in",
                        payload.len(), got
                    );
                    // End the connection instead of walking away from it.
                    match tcp_close(base, dst_ip, src_port, dst_port, our_seq, our_ack, cur, peer_fin) {
                        TcpClose::Done => {}
                        TcpClose::FinWait2 => {
                            crate::kprintln!("[net] tcp send: closed this end; the peer did not")
                        }
                        TcpClose::FinWait1 | TcpClose::NotSent => {
                            crate::kprintln!("[net] tcp send: the connection did NOT close cleanly")
                        }
                    }
                    return true;
                }
            }
            // The retransmit timer. It governs only the UNACKNOWLEDGED case: once
            // the peer has acknowledged the bytes, sending them again would be
            // noise, and the wait for its reply falls back to the spin cap below.
            if !acked && rto_at != 0 && crate::timer::cycles() >= rto_at {
                if retx >= TCP_MAX_RETX {
                    crate::kprintln!(
                        "[net] TCP data: seq {:#010x} unacknowledged after {} retransmissions — the peer is gone",
                        data_seq, retx
                    );
                    return false;
                }
                retx += 1;
                if send_tcp_segment(base, dst_ip, src_port, dst_port, data_seq, our_ack, 0x18, payload) == 0 {
                    crate::kprintln!("[net] TCP retransmit {}: could not rebuild the segment", retx);
                    return false;
                }
                crate::kprintln!(
                    "[net] TCP retransmit {}/{}: {} bytes, seq {:#010x} sent again after {} ms with no ACK",
                    retx, TCP_MAX_RETX, payload.len(), data_seq, rto_ms
                );
                // Back off before the next attempt, and restart the spin cap: a
                // connection that is retransmitting is not a connection that has
                // heard nothing, and it must not be timed out as if it were.
                rto_ms = rto_ms.saturating_mul(2);
                rto_at = tcp_rto_deadline(rto_ms);
                quiet.poke(QUIET_MS);
            }
            if quiet_over(&mut quiet) {
                crate::kprintln!(
                    "[net] TCP data: timed out (acked={} received={} bytes, retransmissions {})",
                    acked, got, retx
                );
                return false;
            }
        }
    }
}

/// The caller stopped a dial (`set_net_abort`): a reset ends the connection at once, with no close handshake to
/// wait for. Returns false (the handler was not done).
unsafe fn dial_stopped(base: u64, dst_ip: &[u8; 4], src_port: u16, dst_port: u16, seq: u32, ack: u32) -> bool {
    send_tcp_segment(base, dst_ip, src_port, dst_port, seq, ack, 0x14, &[]); // RST + ACK
    crate::kprintln!("[net] tcp dial: stopped by the caller (connection reset)");
    false
}

/// Dial `dst_ip`:`dst_port`, send `first`, then CONVERSE: every in-order run of bytes the peer sends goes to
/// `handler`, whose non-empty reply is sent as the next segment (one outstanding reply at a time, resent on the
/// same RTO schedule as `net_tcp_data`). The handler returns false when it is done; the connection is then
/// closed from this end. New code beside `net_tcp_data` (mesh Phase 0, architect review "minimal TCP 4401
/// hook"): no existing caller changes. Returns true if the handler said it was done before anything failed.
pub fn net_tcp_dial_with(dst_ip: [u8; 4], dst_port: u16, first: &[u8], wait_ms: u64, handler: TcpHandler) -> bool {
    #[cfg(feature = "pc")]
    if crate::afrivpn::killswitch_blocks_egress(dst_ip, false, false) {
        return false;
    }
    // SAFETY: exclusive kernel-context access to the device + rings/buffers.
    unsafe {
        let base = match tcp_ready("tcp dial") {
            Some(b) => b,
            None => return false,
        };
        if first.is_empty() || first.len() > TCP_MAX_PAYLOAD {
            crate::kprintln!("[net] tcp dial: first segment must be 1..={} bytes (got {})", TCP_MAX_PAYLOAD, first.len());
            return false;
        }
        let src_port: u16 = 41000 + (crate::rng::next_u32() % 20000) as u16;
        let iss = crate::rng::next_u32();
        let dst_ip = &dst_ip;
        let (mut our_seq, mut our_ack, mut cur) = match tcp_open(base, dst_ip, src_port, dst_port, iss) {
            TcpOpen::Established { our_seq, our_ack, cur } => (our_seq, our_ack, cur),
            TcpOpen::Refused => {
                crate::kprintln!("[net] tcp dial: nothing is listening on port {}", dst_port);
                return false;
            }
            TcpOpen::NoReply => return false,
        };
        // The one outstanding segment: its bytes (kept for retransmission) and its sequence number.
        let mut pending: alloc::vec::Vec<u8> = first.to_vec();
        let mut pending_seq = our_seq;
        if send_tcp_segment(base, dst_ip, src_port, dst_port, our_seq, our_ack, 0x18, &pending) == 0 {
            crate::kprintln!("[net] tcp dial: could not build the first segment");
            return false;
        }
        our_seq = our_seq.wrapping_add(pending.len() as u32);
        let mut unacked = true;
        let mut rto_ms = TCP_RTO_MS;
        let mut rto_at = tcp_rto_deadline(rto_ms);
        let mut retx = 0u32;
        let until = tcp_rto_deadline(wait_ms);
        let mut peer_fin = false;
        let mut done = false;
        let mut segs_in = 0u32;
        let mut segs_out = 1u32;
        let mut quiet = Wait::new(QUIET_MS);
        loop {
            if used_idx(addr_of!(NET_RX_USED.idx)) != cur {
                let uring = addr_of!(NET_RX_USED.ring) as *const UsedElem;
                let elem = read_volatile(uring.add((cur as usize) % QSZ));
                cur = cur.wrapping_add(1);
                RX_RAW_COUNT += 1;
                let _slot = RxSlot(elem.id);
                let fr = rx_bytes(&elem);
                let s = match parse_tcp(fr) {
                    Some(s) => s,
                    None => continue,
                };
                if s.dport != src_port || s.sport != dst_port || s.src != *dst_ip {
                    continue;
                }
                RX_COUNT += 1;
                quiet.poke(QUIET_MS); // this connection's own segment: only these restart it
                if s.flags & 0x04 != 0 {
                    crate::kprintln!("[net] tcp dial: RST from the peer after {} segment(s) in", segs_in);
                    return false;
                }
                if unacked && s.flags & 0x10 != 0 && seq_ge(s.ack, our_seq) {
                    unacked = false;
                    retx = 0;
                    rto_ms = TCP_RTO_MS;
                }
                if s.dlen > 0 {
                    if s.seq != our_ack {
                        // A duplicate (behind us) or a gap (ahead of us): re-ACK where we are and let the
                        // peer resend in order. A run is never handed to the handler twice.
                        send_tcp_segment(base, dst_ip, src_port, dst_port, our_seq, our_ack, 0x10, &[]);
                    } else if done || unacked {
                        // Not ready for a new run (our previous segment is still unacknowledged, or the
                        // handler is finished): leave these bytes unacknowledged, the peer resends them.
                    } else {
                        let input = fr[s.doff..s.doff + s.dlen].to_vec();
                        our_ack = s.seq.wrapping_add(s.dlen as u32);
                        segs_in += 1;
                        // F6: acknowledge the bytes BEFORE the handler runs so a slow
                        // handshake step does not trip the peer's 300 ms RTO.
                        send_tcp_segment(base, dst_ip, src_port, dst_port, our_seq, our_ack, 0x10, &[]);
                        let mut out = alloc::vec::Vec::new();
                        let more = handler(&input, &mut out);
                        if out.len() > TCP_MAX_PAYLOAD {
                            crate::kprintln!(
                                "[net] tcp dial: handler reply of {} byte(s) is past the {}-byte cap, not sent",
                                out.len(), TCP_MAX_PAYLOAD
                            );
                            out.clear();
                            done = true;
                        }
                        if !out.is_empty() {
                            pending = out;
                            pending_seq = our_seq;
                            if send_tcp_segment(base, dst_ip, src_port, dst_port, our_seq, our_ack, 0x18, &pending) == 0 {
                                crate::kprintln!("[net] tcp dial: could not build a reply segment");
                                return false;
                            }
                            our_seq = our_seq.wrapping_add(pending.len() as u32);
                            segs_out += 1;
                            unacked = true;
                            rto_ms = TCP_RTO_MS;
                            rto_at = tcp_rto_deadline(rto_ms);
                            retx = 0;
                        }
                        if !more {
                            done = true;
                        }
                    }
                }
                if !peer_fin && s.flags & 0x01 != 0 && s.seq.wrapping_add(s.dlen as u32) == our_ack {
                    peer_fin = true;
                    our_ack = our_ack.wrapping_add(1);
                    send_tcp_segment(base, dst_ip, src_port, dst_port, our_seq, our_ack, 0x10, &[]);
                    if !done {
                        crate::kprintln!("[net] tcp dial: the peer closed before the handler was done");
                    }
                }
                if net_abort() {
                    return dial_stopped(base, dst_ip, src_port, dst_port, our_seq, our_ack);
                }
                if (done || peer_fin) && !unacked {
                    break;
                }
                continue;
            }
            if quiet.turns() & 0xFF == 0 && net_abort() {
                return dial_stopped(base, dst_ip, src_port, dst_port, our_seq, our_ack);
            }
            if unacked && rto_at != 0 && crate::timer::cycles() >= rto_at {
                if retx >= TCP_MAX_RETX {
                    crate::kprintln!(
                        "[net] tcp dial: seq {:#010x} unacknowledged after {} retransmissions, the peer is gone",
                        pending_seq, retx
                    );
                    return false;
                }
                retx += 1;
                send_tcp_segment(base, dst_ip, src_port, dst_port, pending_seq, our_ack, 0x18, &pending);
                crate::kprintln!(
                    "[net] tcp dial: retransmit {}/{}: {} byte(s), seq {:#010x}",
                    retx, TCP_MAX_RETX, pending.len(), pending_seq
                );
                rto_ms = rto_ms.saturating_mul(2);
                rto_at = tcp_rto_deadline(rto_ms);
                quiet.poke(QUIET_MS);
            }
            if (until != 0 && crate::timer::cycles() >= until) || quiet_over(&mut quiet) {
                crate::kprintln!(
                    "[net] tcp dial: window closed ({} segment(s) out, {} in, done={})",
                    segs_out, segs_in, done
                );
                break;
            }
        }
        crate::kprintln!("[net] tcp dial: {} segment(s) out, {} in, done={}", segs_out, segs_in, done);
        match tcp_close(base, dst_ip, src_port, dst_port, our_seq, our_ack, cur, peer_fin) {
            TcpClose::Done => {}
            TcpClose::FinWait2 => crate::kprintln!("[net] tcp dial: closed this end; the peer did not"),
            TcpClose::FinWait1 | TcpClose::NotSent => {
                crate::kprintln!("[net] tcp dial: the connection did NOT close cleanly")
            }
        }
        done
    }
}

// ---------------------------------------------------------------------------
// The field report's sender (PC only: `report <ip>[:port]`, pc/report.rs).
//
// Every other path in this stack was written for QEMU's user-mode network: it
// sends from 10.0.2.15 and addresses every frame to the gateway's MAC. A spare
// PC on a home router has its own leased address, and the owner's main PC sits
// on the same wire, so the report needs three things the rest of the stack does
// not have: the LEASED source address, the next hop's OWN MAC (ARP for the
// destination when it is on the same subnet, else for the router), and a sender
// that streams many segments rather than one. It is ONE-WAY: it opens one
// connection to the address the owner typed, sends, and closes. Nothing the
// other end sends is read as data, let alone as a command.
// ---------------------------------------------------------------------------

/// While a route is open (the field report, or `route_open`: Dira M1b): (our leased address, the next hop's MAC).
/// Read by `send_tcp_segment`; `None` (the default) leaves every other path as it was.
#[cfg(feature = "pc")]
static mut NET_ROUTE: Option<([u8; 4], [u8; 6])> = None;

/// Put `sip` in a built frame's IPv4 source and recompute both checksums (the IP
/// header's and the TCP one, whose pseudo-header carries the source too).
fn set_src_ip(frame: &mut [u8], sip: &[u8; 4]) {
    if frame.len() < TCP_FRAME_MIN {
        return;
    }
    frame[26..30].copy_from_slice(sip);
    frame[24] = 0;
    frame[25] = 0;
    let ipck = inet_checksum(&frame[14..34]);
    frame[24] = (ipck >> 8) as u8;
    frame[25] = ipck as u8;
    let seg_len = frame.len() - 34;
    let mut pseudo = [0u8; 12];
    pseudo[0..8].copy_from_slice(&frame[26..34]);
    pseudo[9] = 6;
    pseudo[10] = (seg_len >> 8) as u8;
    pseudo[11] = seg_len as u8;
    frame[50] = 0;
    frame[51] = 0;
    let mut sum = inet_sum_add(0, &pseudo);
    sum = inet_sum_add(sum, &frame[34..]);
    let tck = inet_sum_fold(sum);
    frame[50] = (tck >> 8) as u8;
    frame[51] = tck as u8;
}

/// The connection's window in a built frame while a WindowGuard lives (S5c: shared, so ARM's connection gets it too);
/// both checksums are recomputed. With no guard (NO_WINDOW) the frame is left exactly as built.
fn set_window(frame: &mut [u8]) {
    // SAFETY: a plain read of a static that only WindowGuard writes, kernel context.
    let win = unsafe { read_volatile(addr_of!(TCP_WINDOW)) };
    if win > 0xFFFF || frame.len() < TCP_FRAME_MIN {
        return;
    }
    frame[48] = (win >> 8) as u8;
    frame[49] = win as u8;
    let src = [frame[26], frame[27], frame[28], frame[29]];
    set_src_ip(frame, &src);
}

/// Clears `NET_ROUTE` on every way out of `report_send` (route_open has its own guard, `RouteHold`).
#[cfg(feature = "pc")]
struct RouteGuard;
#[cfg(feature = "pc")]
impl Drop for RouteGuard {
    fn drop(&mut self) {
        // SAFETY: a plain store to a static only this file uses, kernel context.
        unsafe { write_volatile(addr_of_mut!(NET_ROUTE), None) }
    }
}

/// Hand receive buffers that nobody read back to the card. Frames that arrive
/// while the shell is idle (a home network's broadcasts: printers, phones, the
/// router) sit in the used ring with no reader, and each one is a buffer the
/// card can no longer fill; after `NBUF` of them the card is deaf. Every buffer
/// not currently offered to the device is, in kernel context between commands,
/// one of those. Returns how many were reclaimed.
#[cfg(feature = "pc")]
unsafe fn rx_reclaim() -> usize {
    if NET_BASE == 0 {
        return 0;
    }
    let mut total = 0;
    for _ in 0..24 {
        let avail = read_volatile(addr_of!(NET_RX_AVAIL.idx));
        let used = used_idx(addr_of!(NET_RX_USED.idx));
        let offered = (avail.wrapping_sub(used) as usize).min(NBUF);
        if offered >= NBUF {
            break;
        }
        let ring = addr_of!(NET_RX_AVAIL.ring) as *const u16;
        let mut owned = [false; NBUF];
        for j in 0..offered {
            let pos = avail.wrapping_sub(1 + j as u16) as usize % QSZ;
            owned[read_volatile(ring.add(pos)) as usize % NBUF] = true;
        }
        let mut n = 0;
        for (id, o) in owned.iter().enumerate() {
            if !o {
                net_rx_recycle(id as u32);
                n += 1;
            }
        }
        total += n;
        if n == 0 {
            break;
        }
    }
    total
}

/// Hand one raw Ethernet frame to the TX queue and wait (briefly) for the device
/// to take it, so the next frame cannot overwrite `TX_BUF` under it.
unsafe fn tx_raw(frame: &[u8]) {
    let tx = addr_of_mut!(TX_BUF) as *mut u8;
    for i in 0..VNET_HDR {
        *tx.add(i) = 0;
    }
    let n = frame.len().min(2048 - VNET_HDR);
    core::ptr::copy_nonoverlapping(frame.as_ptr(), tx.add(VNET_HDR), n);
    let txd = addr_of_mut!(NET_TX_DESC) as *mut Desc;
    write_volatile(txd.add(0), Desc { addr: tx as u64, len: (VNET_HDR + n) as u32, flags: 0, next: 0 });
    let tidx = read_volatile(addr_of!(NET_TX_AVAIL.idx));
    let tring = addr_of_mut!(NET_TX_AVAIL.ring) as *mut u16;
    write_volatile(tring.add((tidx as usize) % QSZ), 0);
    dsb();
    write_volatile(addr_of_mut!(NET_TX_AVAIL.idx), tidx.wrapping_add(1));
    dsb();
    w(NET_BASE, R_QUEUE_NOTIFY, 1);
    tx_settle();
}

/// Wait up to 50 ms for the device to have used every queued TX descriptor.
unsafe fn tx_settle() {
    let end = tcp_rto_deadline(50);
    while used_idx(addr_of!(NET_TX_USED.idx)) != read_volatile(addr_of!(NET_TX_AVAIL.idx)) {
        if end == 0 || crate::timer::cycles() >= end {
            break;
        }
        core::hint::spin_loop();
    }
}

/// An ARP frame: `op` 1 (who-has `tip`) or 2 (`sip` is-at our MAC, to `tmac`).
#[cfg(feature = "pc")]
unsafe fn arp_frame_on(me: [u8; 6], op: u8, sip: &[u8; 4], tmac: &[u8; 6], tip: &[u8; 4]) -> [u8; 42] {
    let mut f = [0u8; 42];
    f[0..6].copy_from_slice(if op == 1 { &[0xff; 6] } else { tmac });
    f[6..12].copy_from_slice(&me);
    f[12] = 0x08;
    f[13] = 0x06;
    f[14..22].copy_from_slice(&[0, 1, 8, 0, 6, 4, 0, op]);
    f[22..28].copy_from_slice(&me);
    f[28..32].copy_from_slice(sip);
    f[32..38].copy_from_slice(if op == 1 { &[0; 6] } else { tmac });
    f[38..42].copy_from_slice(tip);
    f
}

#[cfg(feature = "pc")]
unsafe fn arp_frame(op: u8, sip: &[u8; 4], tmac: &[u8; 6], tip: &[u8; 4]) -> [u8; 42] {
    arp_frame_on(read_volatile(addr_of!(NET_MAC)), op, sip, tmac, tip)
}

/// If `fr` is an ARP request for `our_ip`, answer it (the receiver's PC asks who
/// we are before it replies, and asks again whenever its cache entry expires).
#[cfg(feature = "pc")]
unsafe fn arp_answer(fr: &[u8], our_ip: &[u8; 4]) {
    let a = match crate::netparse::arp(fr) {
        Some(a) if a.op == 1 && a.tpa == *our_ip => a,
        _ => return,
    };
    let f = arp_frame(2, our_ip, &a.sha, &a.spa);
    tx_raw(&f);
}

/// The MAC of `target` on this wire, asking up to three times a second apart.
#[cfg(feature = "pc")]
unsafe fn arp_resolve(target: &[u8; 4], our_ip: &[u8; 4]) -> Option<[u8; 6]> {
    if let Some(mac) = arp_cache_get(target) {
        return Some(mac);
    }
    for _ in 0..3 {
        rx_reclaim();
        let mut cur = used_idx(addr_of!(NET_RX_USED.idx));
        let f = arp_frame(1, our_ip, &[0; 6], target);
        tx_raw(&f);
        let end = tcp_rto_deadline(1000);
        let mut spins = 0u32;
        loop {
            if used_idx(addr_of!(NET_RX_USED.idx)) != cur {
                let uring = addr_of!(NET_RX_USED.ring) as *const UsedElem;
                let elem = read_volatile(uring.add((cur as usize) % QSZ));
                cur = cur.wrapping_add(1);
                RX_RAW_COUNT += 1;
                let _slot = RxSlot(elem.id);
                let fr = rx_bytes(&elem);
                if let Some(a) = crate::netparse::arp(fr) {
                    if a.op == 2 && a.spa == *target {
                        RX_COUNT += 1;
                        arp_cache_put(*target, a.sha);
                        return Some(a.sha);
                    }
                    arp_answer(fr, our_ip);
                } else if let Some(mac) = ipv4_sender_mac(fr, target) {
                    arp_cache_put(*target, mac);
                    return Some(mac);
                }
                continue;
            }
            if end == 0 || crate::timer::cycles() >= end {
                break;
            }
            spins = spins.wrapping_add(1);
            if spins & 0xFF == 0 {
                w(NET_BASE, R_QUEUE_NOTIFY, 0);
            }
            core::hint::spin_loop();
        }
    }
    if (*target == DHCP_GW || *target == DHCP_SRV) && DHCP_SERVER_MAC != [0; 6] {
        arp_cache_put(*target, DHCP_SERVER_MAC);
        return Some(DHCP_SERVER_MAC);
    }
    None
}

/// Why a report could not be delivered, in words for the owner.
#[cfg(feature = "pc")]
pub enum ReportErr {
    NoCard,
    NoLease,
    NoRoute,
    NoArp([u8; 4]),
    Refused,
    NoAnswer,
    Stalled(usize),
    Reset(usize),
}

/// What a delivered report took.
#[cfg(feature = "pc")]
pub struct ReportSent {
    pub segments: u32,
    pub retransmits: u32,
    pub closed: bool,
    pub ms: u64,
}

/// Our leased address, mask and gateway, after a DHCP exchange if there is no
/// lease yet. `None` if the router never answered.
#[cfg(feature = "pc")]
pub fn report_lease() -> Option<([u8; 4], [u8; 4], [u8; 4])> {
    // SAFETY: kernel context; the DHCP statics are written only by net_dhcp.
    unsafe {
        if !DHCP_HAVE {
            rx_reclaim();
            net_dhcp();
        }
        if DHCP_HAVE {
            Some((DHCP_IP, DHCP_MASK, DHCP_GW))
        } else {
            None
        }
    }
}

/// Open one TCP connection to `dst_ip`:`dst_port`, send all of `data`, close.
/// Up to 8 segments of `TCP_MAX_PAYLOAD` are in flight; a silent second (then
/// two, four, eight ...) sends again from the first unacknowledged byte. Whatever
/// the far end sends as data is ignored: this is a one-way channel.
#[cfg(feature = "pc")]
pub fn report_send(dst_ip: [u8; 4], dst_port: u16, data: &[u8]) -> Result<ReportSent, ReportErr> {
    const WIN: usize = 8 * TCP_MAX_PAYLOAD;
    const MAX_TRIES: u32 = 6;
    if crate::afrivpn::killswitch_blocks_egress(dst_ip, false, false) {
        return Err(ReportErr::NoRoute);
    }
    if !net_present() {
        return Err(ReportErr::NoCard);
    }
    let (our_ip, mask, gw) = match report_lease() {
        Some(l) => l,
        None => return Err(ReportErr::NoLease),
    };
    let t0 = crate::timer::cycles();
    // SAFETY: exclusive kernel-context access to the device + rings/buffers.
    unsafe {
        let back = rx_reclaim();
        if back > 0 {
            crate::kprintln!("[report] {} unread network buffer(s) handed back to the card", back);
        }
        let mut on_link = true;
        for i in 0..4 {
            if dst_ip[i] & mask[i] != our_ip[i] & mask[i] {
                on_link = false;
            }
        }
        let hop = if on_link { dst_ip } else { gw };
        if hop == [0; 4] {
            return Err(ReportErr::NoRoute);
        }
        let mac = match arp_resolve(&hop, &our_ip) {
            Some(m) => m,
            None => return Err(ReportErr::NoArp(hop)),
        };
        crate::kprintln!(
            "[report] from {}.{}.{}.{}, {} {}.{}.{}.{} is at {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            our_ip[0], our_ip[1], our_ip[2], our_ip[3],
            if on_link { "receiver" } else { "router" },
            hop[0], hop[1], hop[2], hop[3], mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
        );
        write_volatile(addr_of_mut!(NET_ROUTE), Some((our_ip, mac)));
        let _guard = RouteGuard;
        let base = NET_BASE;
        let dst = &dst_ip;
        let sport: u16 = 41000 + (crate::rng::next_u32() % 20000) as u16;
        let iss = crate::rng::next_u32();
        let mut cur = used_idx(addr_of!(NET_RX_USED.idx));

        // --- open: SYN, resent after 1, 2, 4 ... s of silence ---
        let mut our_ack = 0u32;
        let mut open = false;
        let mut tries = 0;
        let mut rto = 1000u64;
        while !open {
            if tries >= MAX_TRIES {
                return Err(ReportErr::NoAnswer);
            }
            if tries > 0 {
                // say so: a silent minute reads as a frozen PC
                crate::kprintln!(
                    "[report] no answer from {}.{}.{}.{}:{} yet, asking again ({}/{})",
                    dst[0], dst[1], dst[2], dst[3], dst_port, tries + 1, MAX_TRIES
                );
            }
            tries += 1;
            send_tcp_segment(base, dst, sport, dst_port, iss, 0, 0x02, &[]);
            tx_settle();
            let end = tcp_rto_deadline(rto);
            rto = (rto * 2).min(4000); // 1+2+4+4+4+4 s: about 19 s in all
            loop {
                if used_idx(addr_of!(NET_RX_USED.idx)) != cur {
                    let uring = addr_of!(NET_RX_USED.ring) as *const UsedElem;
                    let elem = read_volatile(uring.add((cur as usize) % QSZ));
                    cur = cur.wrapping_add(1);
                    RX_RAW_COUNT += 1;
                    let _slot = RxSlot(elem.id);
                    let fr = rx_bytes(&elem);
                    arp_answer(fr, &our_ip);
                    if let Some(s) = parse_tcp(fr) {
                        if s.dport == sport && s.sport == dst_port && s.src == *dst {
                            RX_COUNT += 1;
                            if s.flags & 0x04 != 0 {
                                return Err(ReportErr::Refused);
                            }
                            if s.flags & 0x12 == 0x12 && s.ack == iss.wrapping_add(1) {
                                our_ack = s.seq.wrapping_add(1);
                                open = true;
                                break;
                            }
                        }
                    }
                    continue;
                }
                if end == 0 || crate::timer::cycles() >= end {
                    break;
                }
                core::hint::spin_loop();
            }
        }
        let seq0 = iss.wrapping_add(1);
        send_tcp_segment(base, dst, sport, dst_port, seq0, our_ack, 0x10, &[]);
        tx_settle();
        crate::kprintln!(
            "[report] connected to {}.{}.{}.{}:{}, sending {} bytes",
            dst[0], dst[1], dst[2], dst[3], dst_port, data.len()
        );

        // --- stream: go-back-N over a fixed window ---
        let len = data.len();
        let (mut acked, mut next) = (0usize, 0usize);
        let (mut segments, mut retransmits, mut silent) = (0u32, 0u32, 0u32);
        let mut rto = 1000u64;
        let mut end = 0u64;
        let mut peer_fin = false;
        while acked < len {
            while next < len && next - acked < WIN {
                let n = (len - next).min(TCP_MAX_PAYLOAD);
                let seq = seq0.wrapping_add(next as u32);
                send_tcp_segment(base, dst, sport, dst_port, seq, our_ack, 0x18, &data[next..next + n]);
                tx_settle();
                segments += 1;
                next += n;
                end = tcp_rto_deadline(rto);
            }
            if used_idx(addr_of!(NET_RX_USED.idx)) != cur {
                let uring = addr_of!(NET_RX_USED.ring) as *const UsedElem;
                let elem = read_volatile(uring.add((cur as usize) % QSZ));
                cur = cur.wrapping_add(1);
                RX_RAW_COUNT += 1;
                let _slot = RxSlot(elem.id);
                let fr = rx_bytes(&elem);
                arp_answer(fr, &our_ip);
                if let Some(s) = parse_tcp(fr) {
                    if s.dport == sport && s.sport == dst_port && s.src == *dst {
                        RX_COUNT += 1;
                        if s.flags & 0x04 != 0 {
                            return Err(ReportErr::Reset(acked));
                        }
                        if s.flags & 0x01 != 0 && !peer_fin {
                            peer_fin = true;
                            our_ack = s.seq.wrapping_add(s.dlen as u32).wrapping_add(1);
                        }
                        if s.flags & 0x10 != 0 {
                            let a = s.ack.wrapping_sub(seq0) as usize;
                            if a > acked && a <= next {
                                acked = a;
                                silent = 0;
                                rto = 1000;
                                end = tcp_rto_deadline(rto);
                            }
                        }
                    }
                }
                continue;
            }
            if end != 0 && crate::timer::cycles() >= end {
                silent += 1;
                if silent >= MAX_TRIES {
                    return Err(ReportErr::Stalled(acked));
                }
                retransmits += 1;
                crate::kprintln!("[report] no acknowledgement for {} ms, sending again from byte {}", rto, acked);
                next = acked; // go back to the first byte not acknowledged
                rto = (rto * 2).min(8000);
                end = tcp_rto_deadline(rto);
            }
            core::hint::spin_loop();
        }

        // --- close: FIN, then the peer's ACK and FIN (not needed for delivery) ---
        let fin_seq = seq0.wrapping_add(len as u32);
        let mut fin_acked = false;
        let mut tries = 0;
        while tries < 3 && !(fin_acked && peer_fin) {
            tries += 1;
            send_tcp_segment(base, dst, sport, dst_port, fin_seq, our_ack, 0x11, &[]);
            tx_settle();
            let end = tcp_rto_deadline(1000);
            loop {
                if used_idx(addr_of!(NET_RX_USED.idx)) != cur {
                    let uring = addr_of!(NET_RX_USED.ring) as *const UsedElem;
                    let elem = read_volatile(uring.add((cur as usize) % QSZ));
                    cur = cur.wrapping_add(1);
                    RX_RAW_COUNT += 1;
                    let _slot = RxSlot(elem.id);
                    let fr = rx_bytes(&elem);
                    arp_answer(fr, &our_ip);
                    if let Some(s) = parse_tcp(fr) {
                        if s.dport == sport && s.sport == dst_port && s.src == *dst {
                            RX_COUNT += 1;
                            if s.flags & 0x04 != 0 {
                                break;
                            }
                            if s.flags & 0x10 != 0 && s.ack == fin_seq.wrapping_add(1) {
                                fin_acked = true;
                            }
                            if s.flags & 0x01 != 0 && !peer_fin {
                                peer_fin = true;
                                our_ack = s.seq.wrapping_add(s.dlen as u32).wrapping_add(1);
                            }
                            if peer_fin {
                                send_tcp_segment(base, dst, sport, dst_port, fin_seq.wrapping_add(1), our_ack, 0x10, &[]);
                                tx_settle();
                            }
                            if fin_acked && peer_fin {
                                break;
                            }
                        }
                    }
                    continue;
                }
                if end == 0 || crate::timer::cycles() >= end {
                    break;
                }
                core::hint::spin_loop();
            }
        }
        let hz = crate::timer::hz().max(1);
        Ok(ReportSent {
            segments,
            retransmits,
            closed: fin_acked && peer_fin,
            ms: crate::timer::cycles().wrapping_sub(t0) * 1000 / hz,
        })
    }
}

// ---------------------------------------------------------------------------
// Segment-layer self-test. Every case runs `build_tcp_frame` against synthetic
// inputs and verifies the frame the way a PEER would — recomputing both
// checksums over the built bytes and requiring them to fold to zero — so it
// checks the bytes rather than re-deriving them the way the builder did.
// This runs on any boot, network or not.
// ---------------------------------------------------------------------------

/// Recompute a built frame's IPv4 and TCP checksums the receiver's way. Both
/// must fold to zero over a frame that already carries its checksum.
fn verify_tcp_frame(frame: &[u8]) -> bool {
    if frame.len() < TCP_FRAME_MIN {
        return false;
    }
    if inet_sum_fold(inet_sum_add(0, &frame[14..34])) != 0 {
        return false;
    }
    let ip_total = ((frame[16] as usize) << 8) | (frame[17] as usize);
    if ip_total + 14 != frame.len() {
        return false;
    }
    let seg_len = ip_total - 20;
    let mut pseudo = [0u8; 12];
    pseudo[0..4].copy_from_slice(&frame[26..30]);
    pseudo[4..8].copy_from_slice(&frame[30..34]);
    pseudo[9] = 6;
    pseudo[10] = (seg_len >> 8) as u8;
    pseudo[11] = seg_len as u8;
    let mut sum = inet_sum_add(0, &pseudo);
    sum = inet_sum_add(sum, &frame[34..34 + 20]);
    sum = inet_sum_add(sum, &frame[54..]);
    inet_sum_fold(sum) == 0
}

/// Run the segment builder against synthetic segments. Prints one line per case
/// and a tally; returns (passed, total).
pub fn tcp_seg_selftest() -> (u32, u32) {
    let dmac = [0x52, 0x55, 0x0a, 0x00, 0x02, 0x02];
    let smac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
    let mut buf = [0u8; 12 + TCP_FRAME_MIN + TCP_MAX_PAYLOAD];
    let mut pass = 0u32;
    let mut total = 0u32;
    let case = |name: &str, ok: bool, pass: &mut u32, total: &mut u32| {
        *total += 1;
        if ok {
            *pass += 1;
        }
        crate::kprintln!("[tcpseg] {:<34} {}", name, if ok { "ok" } else { "FAILED" });
    };

    // 1. A data-less SYN is exactly the 54-byte frame the handshake sends.
    let n = build_tcp_frame(&mut buf, &dmac, &smac, &GW_IP, 40001, 80, 0x1234_5678, 0, 0x02, &[]);
    let ok = n == 54
        && buf[12] == 0x08
        && buf[13] == 0x00
        && buf[14 + 9] == 6
        && buf[34 + 13] == 0x02
        && ((buf[34] as u16) << 8 | buf[35] as u16) == 40001
        && ((buf[36] as u16) << 8 | buf[37] as u16) == 80
        && verify_tcp_frame(&buf[..n]);
    case("SYN, no payload", ok, &mut pass, &mut total);

    // 2. Sequence and ack land where the peer reads them.
    let n = build_tcp_frame(&mut buf, &dmac, &smac, &GW_IP, 40001, 80, 0xdead_beef, 0xfeed_face, 0x10, &[]);
    let seq = (buf[38] as u32) << 24 | (buf[39] as u32) << 16 | (buf[40] as u32) << 8 | buf[41] as u32;
    let ack = (buf[42] as u32) << 24 | (buf[43] as u32) << 16 | (buf[44] as u32) << 8 | buf[45] as u32;
    case(
        "ACK seq/ack big-endian",
        n == 54 && seq == 0xdead_beef && ack == 0xfeed_face && verify_tcp_frame(&buf[..n]),
        &mut pass, &mut total,
    );

    // 3. An even payload: length, IP total length, and the bytes themselves.
    let data = b"AFRISOVERA";
    let n = build_tcp_frame(&mut buf, &dmac, &smac, &GW_IP, 40002, 9099, 1, 1, 0x18, data);
    let ip_total = (buf[16] as usize) << 8 | buf[17] as usize;
    case(
        "10-byte payload (even)",
        n == 64 && ip_total == 50 && buf[54..64] == data[..] && verify_tcp_frame(&buf[..n]),
        &mut pass, &mut total,
    );

    // 4. An ODD payload — the case the pad byte exists for, and the one a
    //    data-less builder never had to be right about.
    let data = b"odd!";
    let odd: [u8; 5] = [data[0], data[1], data[2], data[3], b'?'];
    let n = build_tcp_frame(&mut buf, &dmac, &smac, &GW_IP, 40002, 9099, 7, 9, 0x18, &odd);
    case(
        "5-byte payload (odd, padded)",
        n == 59 && buf[54..59] == odd[..] && verify_tcp_frame(&buf[..n]),
        &mut pass, &mut total,
    );

    // 5. A payload whose bytes sum to zero in ones-complement is the shape that
    //    makes a checksum look right for the wrong reason.
    let ffff = [0xffu8, 0xff, 0x00, 0x00];
    let n = build_tcp_frame(&mut buf, &dmac, &smac, &GW_IP, 40002, 9099, 3, 4, 0x18, &ffff);
    case(
        "payload of 0xffff words",
        n == 58 && verify_tcp_frame(&buf[..n]),
        &mut pass, &mut total,
    );

    // 6. The largest payload still builds and still verifies.
    let big = [0x5au8; TCP_MAX_PAYLOAD];
    let n = build_tcp_frame(&mut buf, &dmac, &smac, &GW_IP, 40002, 9099, 11, 12, 0x18, &big);
    case(
        "TCP_MAX_PAYLOAD builds",
        n == TCP_FRAME_MIN + TCP_MAX_PAYLOAD && verify_tcp_frame(&buf[..n]),
        &mut pass, &mut total,
    );

    // 7. One byte over is refused, not truncated.
    let over = [0x5au8; TCP_MAX_PAYLOAD + 1];
    let n = build_tcp_frame(&mut buf, &dmac, &smac, &GW_IP, 40002, 9099, 11, 12, 0x18, &over);
    case("payload over the cap refused", n == 0, &mut pass, &mut total);

    // 8. So is a buffer that cannot hold the frame.
    let mut small = [0u8; 53];
    let n = build_tcp_frame(&mut small, &dmac, &smac, &GW_IP, 40002, 9099, 1, 1, 0x02, &[]);
    case("undersized buffer refused", n == 0, &mut pass, &mut total);

    // 9. The verifier has to be able to FAIL, or cases 1-6 prove nothing: flip
    //    one payload byte after the checksum was computed over the old one.
    let n = build_tcp_frame(&mut buf, &dmac, &smac, &GW_IP, 40002, 9099, 1, 1, 0x18, b"AFRISOVERA");
    let good = verify_tcp_frame(&buf[..n]);
    buf[54] ^= 0x01;
    let bad = verify_tcp_frame(&buf[..n]);
    case("a flipped byte fails the check", good && !bad, &mut pass, &mut total);

    // 10. And a corrupted IP header is caught by the other checksum.
    let n = build_tcp_frame(&mut buf, &dmac, &smac, &GW_IP, 40002, 9099, 1, 1, 0x18, b"AFRISOVERA");
    buf[22] ^= 0x08; // TTL
    case("a flipped IP header byte fails", !verify_tcp_frame(&buf[..n]), &mut pass, &mut total);

    crate::kprintln!("[tcpseg] {}/{} passed", pass, total);
    (pass, total)
}

// ===========================================================================
// virtio-blk (device id 2): persistent block storage. Reuses the split-virtqueue
// machinery. A request is a 3-descriptor chain: a 16-byte header (device-read), a
// 512-byte data buffer, and a 1-byte status (device-write). One request queue (0).
// ===========================================================================

const BLK_T_IN: u32 = 0; // read (device -> memory)
const BLK_T_OUT: u32 = 1; // write (memory -> device)

static mut BLK_BASE: u64 = 0;
static mut BLK_CAP: u64 = 0; // capacity in 512-byte sectors
static mut BLK_DESC: DescTable = DescTable { d: [DESC0; QSZ] };
static mut BLK_AVAIL: AvailRing = AvailRing { flags: 0, idx: 0, ring: [0; QSZ] };
static mut BLK_USED: UsedRing = UsedRing { flags: 0, idx: 0, ring: [UsedElem { id: 0, len: 0 }; QSZ] };
static mut BLK_HDR: [u8; 16] = [0; 16];
static mut BLK_DATA: [u8; 512] = [0; 512];
static mut BLK_STATUS: [u8; 1] = [0; 1];
/// AFR-0011 V2: a write that failed since the last `blk_flush` (the architect's rule 1: write errors are sticky,
/// cleared only by a blk_flush that returns).
static mut BLK_WERR: bool = false;

fn blk_setup(base: u64) -> bool {
    // SAFETY: MMIO on a detected virtio-blk device; single-threaded bring-up.
    unsafe {
        w(base, R_STATUS, 0);
        let mut st = S_ACK;
        w(base, R_STATUS, st);
        st |= S_DRIVER;
        w(base, R_STATUS, st);
        w(base, R_DRIVER_FEATURES_SEL, 0);
        w(base, R_DRIVER_FEATURES, 0);
        w(base, R_DRIVER_FEATURES_SEL, 1);
        w(base, R_DRIVER_FEATURES, 1); // VIRTIO_F_VERSION_1
        st |= S_FEATURES_OK;
        w(base, R_STATUS, st);
        if r(base, R_STATUS) & S_FEATURES_OK == 0 {
            crate::kprintln!("[virtio-blk] FEATURES_OK rejected");
            w(base, R_STATUS, S_FAILED);
            return false;
        }
        // Capacity: 8-byte LE sector count at config offset 0.
        let mut cap = 0u64;
        for i in 0..8 {
            cap |= (read_volatile((base + R_CONFIG + i as u64) as *const u8) as u64) << (i * 8);
        }
        BLK_CAP = cap;
        queue_setup(
            base,
            0,
            addr_of_mut!(BLK_DESC) as u64,
            addr_of_mut!(BLK_AVAIL) as u64,
            addr_of_mut!(BLK_USED) as u64,
        );
        st |= S_DRIVER_OK;
        w(base, R_STATUS, st);
        BLK_BASE = base;
        crate::kprintln!(
            "[virtio-blk] up @ {:#010x}, capacity {} sectors ({} KiB)",
            base, cap, cap * 512 / 1024
        );
        true
    }
}

/// Issue one block request (read or write) for `sector`; returns the status byte
/// (0 = OK). Data flows through BLK_DATA.
unsafe fn blk_request(kind: u32, sector: u64) -> u8 {
    let base = BLK_BASE;
    let hdr = addr_of_mut!(BLK_HDR) as *mut u8;
    wr32(hdr, 0, kind);
    wr32(hdr, 4, 0);
    let sb = sector.to_le_bytes();
    for i in 0..8 {
        *hdr.add(8 + i) = sb[i];
    }
    *(addr_of_mut!(BLK_STATUS) as *mut u8) = 0xff; // sentinel

    let d = addr_of_mut!(BLK_DESC) as *mut Desc;
    write_volatile(d.add(0), Desc { addr: addr_of_mut!(BLK_HDR) as u64, len: 16, flags: F_NEXT, next: 1 });
    // read: device writes the data buffer; write: device reads it.
    let data_flags = if kind == BLK_T_IN { F_WRITE | F_NEXT } else { F_NEXT };
    write_volatile(d.add(1), Desc { addr: addr_of_mut!(BLK_DATA) as u64, len: 512, flags: data_flags, next: 2 });
    write_volatile(d.add(2), Desc { addr: addr_of_mut!(BLK_STATUS) as u64, len: 1, flags: F_WRITE, next: 0 });

    let avail = addr_of_mut!(BLK_AVAIL);
    let idx = read_volatile(addr_of!((*avail).idx));
    let ring = addr_of_mut!((*avail).ring) as *mut u16;
    write_volatile(ring.add((idx as usize) % QSZ), 0);
    dsb();
    write_volatile(addr_of_mut!((*avail).idx), idx.wrapping_add(1));
    dsb();
    let prev = used_idx(addr_of!(BLK_USED.idx));
    w(base, R_QUEUE_NOTIFY, 0);
    let mut spins = 0u64;
    while used_idx(addr_of!(BLK_USED.idx)) == prev {
        spins += 1;
        if spins > 60_000_000 {
            crate::kprintln!("[virtio-blk] request timeout");
            return 0xff;
        }
    }
    read_volatile(addr_of!(BLK_STATUS) as *const u8)
}

/// Read sector `n` into `out`. Returns true on success.
pub fn read_sector(n: u64, out: &mut [u8; 512]) -> bool {
    if !blk_present() {
        return false;
    }
    // SAFETY: exclusive kernel-context access to the device + buffers.
    unsafe {
        if blk_request(BLK_T_IN, n) != 0 {
            return false;
        }
        let src = addr_of!(BLK_DATA) as *const u8;
        for i in 0..512 {
            out[i] = *src.add(i);
        }
        true
    }
}

/// Write `data` to sector `n`. Returns true on success.
pub fn write_sector(n: u64, data: &[u8; 512]) -> bool {
    if !blk_present() {
        return false;
    }
    // SAFETY: exclusive kernel-context access to the device + buffers.
    unsafe {
        let dst = addr_of_mut!(BLK_DATA) as *mut u8;
        for i in 0..512 {
            *dst.add(i) = data[i];
        }
        let ok = blk_request(BLK_T_OUT, n) == 0;
        if !ok {
            BLK_WERR = true;
        }
        ok
    }
}

/// AFR-0011 V2: every write acknowledged before this call is on the medium. Each request above waits for its
/// completion, and VIRTIO_BLK_F_FLUSH is not negotiated (blk_setup offers only VERSION_1). QEMU turns its write
/// cache off when the driver does not take F_FLUSH, so it writes each request through before reporting it complete:
/// a completed write is already on the medium and nothing is sent. Any other host must negotiate F_FLUSH and send
/// a T_FLUSH request here first (architect, V2 verdict). False after a failed write since the last call.
pub fn blk_flush() -> bool {
    if !blk_present() {
        return false;
    }
    // SAFETY: scalar statics, kernel context, single core.
    unsafe {
        let ok = !BLK_WERR;
        BLK_WERR = false;
        ok
    }
}

/// How the last `blk_flush` was confirmed, for `blkflush` (the PC's disk.rs has its own; nothing to add here).
pub fn blk_note() -> &'static str {
    ""
}

/// U4's read-only disks (pc/disk.rs); the ARM kernel has no trial boot.
pub fn disk_read_only() -> bool {
    false
}

/// The PC rig's read-only trial switch (pc/disk.rs); the ARM kernel has none.
pub fn vfs1_trial_test() -> bool {
    false
}

/// The PC rig's short-memory switch (pc/disk.rs); the ARM kernel has none.
pub fn vfs1_heapshort_test() -> bool {
    false
}

/// Which disk `blk_flush` answers for (for `blkflush`; the PC's disk.rs has its own).
pub fn blk_name() -> &'static str {
    if blk_present() {
        "virtio"
    } else {
        "none"
    }
}

pub fn blk_present() -> bool {
    // SAFETY: scalar read.
    unsafe { BLK_BASE != 0 }
}
pub fn blk_capacity() -> u64 {
    // SAFETY: scalar read.
    unsafe { BLK_CAP }
}

/// Write a known pattern to a sector, read it back, and confirm it matches —
/// proof that persistent block I/O works end to end.
pub fn blk_selftest() -> bool {
    if !blk_present() {
        return false;
    }
    let sector = 100u64;
    let mut pat = [0u8; 512];
    for i in 0..512 {
        pat[i] = (i as u8) ^ 0x5a;
    }
    if !write_sector(sector, &pat) {
        crate::kprintln!("[virtio-blk] self-test: write failed");
        return false;
    }
    let mut rb = [0u8; 512];
    if !read_sector(sector, &mut rb) {
        crate::kprintln!("[virtio-blk] self-test: read failed");
        return false;
    }
    if rb == pat {
        crate::kprintln!("[virtio-blk] blk self-test OK (wrote+read sector {})", sector);
        true
    } else {
        crate::kprintln!("[virtio-blk] blk self-test FAILED (data mismatch)");
        false
    }
}

// ===========================================================================
// virtio-rng (device id 4): a hardware entropy source. One virtqueue; each
// request is a single device-WRITABLE buffer the device fills with random
// bytes. Reuses the split-virtqueue machinery. Used to strengthen the RNG seed
// (rng.rs) with real device entropy when the host provides -device
// virtio-rng-device; the OS boots fine without it (falls back to timer entropy).
// ===========================================================================

static mut RNG_BASE: u64 = 0;
static mut RNG_DESC: DescTable = DescTable { d: [DESC0; QSZ] };
static mut RNG_AVAIL: AvailRing = AvailRing { flags: 0, idx: 0, ring: [0; QSZ] };
static mut RNG_USED: UsedRing = UsedRing { flags: 0, idx: 0, ring: [UsedElem { id: 0, len: 0 }; QSZ] };
static mut RNG_BUF: [u8; 64] = [0; 64];

/// Bring up the virtio entropy device: negotiate VERSION_1, arm one queue.
fn rng_setup(base: u64) -> bool {
    // SAFETY: MMIO on a detected virtio-rng device; single-threaded bring-up.
    unsafe {
        w(base, R_STATUS, 0);
        let mut st = S_ACK;
        w(base, R_STATUS, st);
        st |= S_DRIVER;
        w(base, R_STATUS, st);
        w(base, R_DRIVER_FEATURES_SEL, 0);
        w(base, R_DRIVER_FEATURES, 0);
        w(base, R_DRIVER_FEATURES_SEL, 1);
        w(base, R_DRIVER_FEATURES, 1); // VIRTIO_F_VERSION_1
        st |= S_FEATURES_OK;
        w(base, R_STATUS, st);
        if r(base, R_STATUS) & S_FEATURES_OK == 0 {
            crate::kprintln!("[virtio-rng] FEATURES_OK rejected");
            w(base, R_STATUS, S_FAILED);
            return false;
        }
        queue_setup(
            base,
            0,
            addr_of_mut!(RNG_DESC) as u64,
            addr_of_mut!(RNG_AVAIL) as u64,
            addr_of_mut!(RNG_USED) as u64,
        );
        st |= S_DRIVER_OK;
        w(base, R_STATUS, st);
        RNG_BASE = base;
        crate::kprintln!("[virtio-rng] up @ {:#010x} (hardware entropy source)", base);
        true
    }
}

/// True if a virtio entropy device was negotiated.
pub fn rng_present() -> bool {
    // SAFETY: scalar read.
    unsafe { RNG_BASE != 0 }
}

/// Fill `buf` (up to 64 bytes) with random bytes from the virtio entropy device.
/// Returns the number of bytes obtained, or 0 if there is no device / on timeout.
pub fn virtio_entropy(buf: &mut [u8]) -> usize {
    if !rng_present() {
        return 0;
    }
    // SAFETY: exclusive kernel-context access to the device + its ring/buffer.
    unsafe {
        let base = RNG_BASE;
        let want = buf.len().min(64) as u32;
        // A single device-writable descriptor pointing at RNG_BUF.
        let d = addr_of_mut!(RNG_DESC) as *mut Desc;
        write_volatile(
            d.add(0),
            Desc { addr: addr_of_mut!(RNG_BUF) as u64, len: want, flags: F_WRITE, next: 0 },
        );
        let avail = addr_of_mut!(RNG_AVAIL);
        let idx = read_volatile(addr_of!((*avail).idx));
        let ring = addr_of_mut!((*avail).ring) as *mut u16;
        write_volatile(ring.add((idx as usize) % QSZ), 0);
        dsb();
        write_volatile(addr_of_mut!((*avail).idx), idx.wrapping_add(1));
        dsb();
        let prev = used_idx(addr_of!(RNG_USED.idx));
        w(base, R_QUEUE_NOTIFY, 0);
        let mut spins = 0u64;
        while used_idx(addr_of!(RNG_USED.idx)) == prev {
            spins += 1;
            if spins > 60_000_000 {
                return 0;
            }
        }
        // The used element's `len` is how many bytes the device wrote.
        let uring = addr_of!(RNG_USED.ring) as *const UsedElem;
        let elem = read_volatile(uring.add((prev as usize) % QSZ));
        let got = (elem.len as usize).min(buf.len()).min(64);
        let src = addr_of!(RNG_BUF) as *const u8;
        for i in 0..got {
            buf[i] = *src.add(i);
        }
        got
    }
}

// ---------------------------------------------------------------------------
// Dira M1b: the PC on a real network (DIRA_M1B_PLAN.md; architect's verdict, ARCHITECT_REVIEWS 14 Nov "Dira M1b").
// All of it is PC-only and sits here at the end of the file, so the ARM image's lines do not move. It reuses the
// field report's way of reaching a real network (the lease, the next hop, ARP, NET_ROUTE) for any kernel caller,
// asks the stop hook (`set_net_abort`) in every wait, and asks DNS from the leased address with a random id and
// port, believing only the answer that passes pc/dnscheck.rs.
// ---------------------------------------------------------------------------

/// The fix-ups a TCP frame gets on the PC before it is sent: MSS 1460 on a SYN, then the route's source address.
#[cfg(feature = "pc")]
fn pc_send_fixups(frame: &mut [u8], len: usize, flags: u8, route: Option<([u8; 4], [u8; 6])>) -> usize {
    let len = if flags == 0x02 { add_mss(frame, len) } else { len };
    if let Some((sip, _)) = route {
        set_src_ip(&mut frame[..len], &sip);
    }
    len
}

/// The receive window a ring-3 connection advertises (NO_WINDOW: the builder's 65,535; shared since S5c). A process
/// reads one segment a call, and the rtl8139's frames reach the receive ring only when the kernel polls (32 in its own ring): a 64 KiB window let
/// the server send ~45 segments at once, the card dropped the rest, and big.html crawled on retransmit timers (36 KB
/// in 30 s, pc-dira-net, 14 Nov). Eight segments keeps every card's ring ahead of the sender.
static mut TCP_WINDOW: u32 = NO_WINDOW;
/// TCP_WINDOW's "leave the builder's window" value (a zero window must be sayable).
const NO_WINDOW: u32 = u32::MAX;
/// The connection's receive buffer: eight segments. The window it advertises is the buffer's free space (RFC 793), so
/// the sender can never send more than Dira has room for: an in-order segment is never dropped for want of room.
const CONN_BUF: usize = 8 * 1460;
/// Sets TCP_WINDOW for the frames built while it lives, and puts NO_WINDOW back when it drops, on every way out
/// (architect's S3+S4 merge review: no later kernel frame may carry a ring-3 connection's window).
struct WindowGuard;
impl WindowGuard {
    fn set(win: usize) -> WindowGuard {
        // SAFETY: a plain store to a static that only set_window reads, kernel context.
        unsafe { write_volatile(addr_of_mut!(TCP_WINDOW), win.min(0xFFFF) as u32) };
        WindowGuard
    }
}
impl Drop for WindowGuard {
    fn drop(&mut self) {
        // SAFETY: as in `set`.
        unsafe { write_volatile(addr_of_mut!(TCP_WINDOW), NO_WINDOW) };
    }
}
/// The window last advertised, so a read that frees room after a small window sends an update.
static mut CONN_ADV: usize = CONN_BUF;

/// The SYN carries MSS 1460: without it a server may send only RFC 879's default 536 bytes a segment, each one
/// ACKed. Appends the 4-byte option to a SYN built with no options (TX_BUF has room), fixes the lengths and both
/// checksums, and returns the new length.
#[cfg(feature = "pc")]
fn add_mss(frame: &mut [u8], len: usize) -> usize {
    if len != TCP_FRAME_MIN || frame.len() < len + 4 || frame[46] != 0x50 {
        return len;
    }
    let mss = crate::afrivpn::tcp_params().mss;
    frame[len..len + 4].copy_from_slice(&[2, 4, (mss >> 8) as u8, mss as u8]);
    frame[46] = 0x60; // data offset: 6 words
    let total = (20 + 24) as u16;
    frame[16] = (total >> 8) as u8;
    frame[17] = total as u8;
    let src = [frame[26], frame[27], frame[28], frame[29]];
    set_src_ip(&mut frame[..len + 4], &src); // recomputes both checksums for the new length
    len + 4
}

/// Why `route_open` could not open a route.
#[cfg(feature = "pc")]
pub enum RouteErr {
    NoCard,
    NoLease,
    NoRoute,
    NoArp([u8; 4]),
    /// another caller's route is open (one at a time)
    Busy,
    /// the caller asked to stop (`set_net_abort`)
    Stopped,
}

/// An open route; dropping it closes the route and gives back the QEMU gateway state it borrowed.
#[cfg(feature = "pc")]
pub struct RouteHold {
    gw_was: bool,
    pub our_ip: [u8; 4],
    pub hop: [u8; 4],
}

#[cfg(feature = "pc")]
impl Drop for RouteHold {
    fn drop(&mut self) {
        // SAFETY: plain stores to statics only kernel-context network code uses.
        unsafe {
            write_volatile(addr_of_mut!(NET_ROUTE), None);
            GW_KNOWN = self.gw_was;
        }
    }
}

/// Open the route to `dst_ip` on a real network for any kernel caller (Dira M1b), the field report's way: our
/// leased address (a DHCP exchange if there is none yet), the destination itself when it is on our subnet, else the
/// router, and that next hop's MAC by ARP. Until the hold drops, every TCP segment goes from the leased address to
/// that MAC. One route at a time: a second caller is refused (Busy), never overwrites the first. `who` prefixes the
/// line, `receiver` names an on-link destination ("server", "name server").
///
/// The TCP waits ask `GW_KNOWN` (QEMU's gateway) before they start; on a real network there is no such gateway, and
/// the route's MAC is used instead, so the hold marks it known and gives the old value back when it drops.
#[cfg(feature = "pc")]
pub fn route_open(dst_ip: [u8; 4], who: &str, receiver: &str) -> Result<RouteHold, RouteErr> {
    if crate::afrivpn::killswitch_blocks_egress(dst_ip, false, false) {
        return Err(RouteErr::NoRoute);
    }
    if !net_present() {
        return Err(RouteErr::NoCard);
    }
    // SAFETY: exclusive kernel-context access to the device + rings/buffers and the network statics.
    unsafe {
        if read_volatile(addr_of!(NET_ROUTE)).is_some() {
            return Err(RouteErr::Busy);
        }
        if !DHCP_HAVE {
            rx_reclaim();
            if !dhcp_stoppable() {
                return Err(if net_abort() { RouteErr::Stopped } else { RouteErr::NoLease });
            }
        }
        let (our_ip, mask, gw) = (DHCP_IP, DHCP_MASK, DHCP_GW);
        let back = rx_reclaim();
        if back > 0 {
            crate::kprintln!("{} {} unread network buffer(s) handed back to the card", who, back);
        }
        let on_link = (0..4).all(|i| dst_ip[i] & mask[i] == our_ip[i] & mask[i]);
        let hop = if on_link { dst_ip } else { gw };
        if hop == [0; 4] {
            return Err(RouteErr::NoRoute);
        }
        let mac = match arp_resolve_stoppable(&hop, &our_ip) {
            Some(m) => m,
            None if net_abort() => return Err(RouteErr::Stopped),
            None => return Err(RouteErr::NoArp(hop)),
        };
        crate::kprintln!(
            "{} from {}.{}.{}.{}, {} {}.{}.{}.{} is at {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            who,
            our_ip[0], our_ip[1], our_ip[2], our_ip[3],
            if on_link { receiver } else { "router" },
            hop[0], hop[1], hop[2], hop[3], mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
        );
        write_volatile(addr_of_mut!(NET_ROUTE), Some((our_ip, mac)));
        let gw_was = GW_KNOWN;
        GW_KNOWN = true;
        Ok(RouteHold { gw_was, our_ip, hop })
    }
}

/// `arp_resolve` that also asks the stop hook while it waits (the report's own stays as it was).
#[cfg(feature = "pc")]
unsafe fn arp_resolve_stoppable(target: &[u8; 4], our_ip: &[u8; 4]) -> Option<[u8; 6]> {
    if let Some(mac) = arp_cache_get(target) {
        return Some(mac);
    }
    for _ in 0..3 {
        rx_reclaim();
        let mut cur = read_volatile(addr_of!(NET_RX_USED.idx));
        let f = arp_frame(1, our_ip, &[0; 6], target);
        tx_raw(&f);
        let end = tcp_rto_deadline(1000);
        let mut spins = 0u32;
        loop {
            if read_volatile(addr_of!(NET_RX_USED.idx)) != cur {
                let uring = addr_of!(NET_RX_USED.ring) as *const UsedElem;
                let elem = read_volatile(uring.add((cur as usize) % QSZ));
                cur = cur.wrapping_add(1);
                RX_RAW_COUNT += 1;
                let _slot = RxSlot(elem.id);
                let fr = rx_bytes(&elem);
                if let Some(a) = crate::netparse::arp(fr) {
                    if a.op == 2 && a.spa == *target {
                        RX_COUNT += 1;
                        arp_cache_put(*target, a.sha);
                        return Some(a.sha);
                    }
                    arp_answer(fr, our_ip);
                } else if let Some(mac) = ipv4_sender_mac(fr, target) {
                    arp_cache_put(*target, mac);
                    return Some(mac);
                }
                continue;
            }
            if end == 0 || crate::timer::cycles() >= end {
                break;
            }
            spins = spins.wrapping_add(1);
            if spins & 0xFF == 0 {
                if net_abort() {
                    return None;
                }
                w(NET_BASE, R_QUEUE_NOTIFY, 0);
            }
            core::hint::spin_loop();
        }
    }
    if (*target == DHCP_GW || *target == DHCP_SRV) && DHCP_SERVER_MAC != [0; 6] {
        arp_cache_put(*target, DHCP_SERVER_MAC);
        return Some(DHCP_SERVER_MAC);
    }
    None
}

/// `net_dhcp` that asks the stop hook while it waits for the OFFER and the ACK (`net_dhcp` itself is shared with the
/// ARM kernel and stays as it was). The same messages, xid and lines.
#[cfg(feature = "pc")]
unsafe fn dhcp_stoppable() -> bool {
    dhcp_exchange(NET_BASE, true)
}


/// The name server the lease named (`dhcp_dns`), asked through an open route (Dira M1b, the must-fix): a random id
/// and a random source port from 49152, and an answer believed only if it passes `dnscheck::check`. Two tries of
/// 2 s. If the leased DNS times out without answering, falls back to 1.1.1.1 and 8.8.8.8 via `dhcp_gw`.
#[cfg(feature = "pc")]
pub fn dns_resolve_routed(name: &str) -> Option<[u8; 4]> {
    s3_dns_resolve_routed(name)
}

/// One A question asked the checked way (Dira M1b; shared since S5c): from `our_ip` through `mac` to `server`, with
/// the id and source port the caller drew, believed only if the answer passes `dnscheck::check`. Two tries of 2 s.
fn dns_ask(name: &str, our_ip: [u8; 4], mac: [u8; 6], server: [u8; 4], id: u16, port: u16) -> Option<[u8; 4]> {
    dns_ask_inner(name, our_ip, mac, server, id, port).flatten()
}

/// Returns `Some(Some(ip))` on A record, `Some(None)` on NXDOMAIN/empty answer, or `None` on timeout/stop.
fn dns_ask_inner(
    name: &str,
    our_ip: [u8; 4],
    mac: [u8; 6],
    server: [u8; 4],
    id: u16,
    port: u16,
) -> Option<Option<[u8; 4]>> {
    use crate::dnscheck::{self, Verdict};
    // SAFETY: exclusive kernel-context access to the device + rings/buffers.
    unsafe {
        let mut q = [0u8; 260];
        let qlen = match dnscheck::question(name, &mut q) {
            Some(l) => l,
            None => {
                crate::kprintln!("[net] dns: '{}' is not a name this stack can ask about", name);
                return None;
            }
        };
        let mut msg = [0u8; dnscheck::QUERY_MAX];
        let mlen = dnscheck::query(id, &q[..qlen], &mut msg);
        // Ethernet (to the next hop), IPv4 (leased address to the name server), UDP (our port to 53)
        let mut fr = [0u8; 14 + 20 + 8 + dnscheck::QUERY_MAX];
        fr[..6].copy_from_slice(&mac);
        fr[6..12].copy_from_slice(&read_volatile(addr_of!(NET_MAC)));
        fr[12] = 0x08;
        let total = 20 + 8 + mlen;
        fr[14] = 0x45;
        fr[16] = (total >> 8) as u8;
        fr[17] = total as u8;
        fr[22] = 64;
        fr[23] = 17;
        fr[26..30].copy_from_slice(&our_ip);
        fr[30..34].copy_from_slice(&server);
        let ipck = inet_checksum(&fr[14..34]);
        fr[24] = (ipck >> 8) as u8;
        fr[25] = ipck as u8;
        let ulen = 8 + mlen;
        fr[34] = (port >> 8) as u8;
        fr[35] = port as u8;
        fr[36] = 0;
        fr[37] = 53;
        fr[38] = (ulen >> 8) as u8;
        fr[39] = ulen as u8;
        fr[42..42 + mlen].copy_from_slice(&msg[..mlen]);
        let flen = 42 + mlen;
        let mut pseudo = [0u8; 12];
        pseudo[0..4].copy_from_slice(&our_ip);
        pseudo[4..8].copy_from_slice(&server);
        pseudo[9] = 17;
        pseudo[10] = (ulen >> 8) as u8;
        pseudo[11] = ulen as u8;
        let mut usum = inet_sum_add(0, &pseudo);
        usum = inet_sum_add(usum, &fr[34..flen]);
        let uck = match inet_sum_fold(usum) {
            0 => 0xFFFF,
            c => c,
        };
        fr[40] = (uck >> 8) as u8;
        fr[41] = uck as u8;
        let mut dropped = 0u32;
        let mut answer = None;
        'tries: for _ in 0..2 {
            #[cfg(feature = "pc")]
            rx_reclaim();
            let mut cur = read_volatile(addr_of!(NET_RX_USED.idx));
            tx_raw(&fr[..flen]);
            crate::kprintln!(
                "[net] dns query {} -> {}.{}.{}.{}:53 (UDP) from {}.{}.{}.{}",
                name, server[0], server[1], server[2], server[3], our_ip[0], our_ip[1], our_ip[2], our_ip[3]
            );
            let end = tcp_rto_deadline(2000);
            let mut spins = 0u32;
            loop {
                if read_volatile(addr_of!(NET_RX_USED.idx)) != cur {
                    let uring = addr_of!(NET_RX_USED.ring) as *const UsedElem;
                    let elem = read_volatile(uring.add((cur as usize) % QSZ));
                    cur = cur.wrapping_add(1);
                    RX_RAW_COUNT += 1;
                    let _slot = RxSlot(elem.id);
                    let rf = rx_bytes(&elem);
                    #[cfg(feature = "pc")]
                    arp_answer(rf, &our_ip);
                    match dnscheck::check(rf, server, port, id, &q[..qlen]) {
                        Verdict::Answer(a) => {
                            RX_COUNT += 1;
                            answer = Some(a);
                            break 'tries;
                        }
                        Verdict::Dropped => dropped += 1,
                        Verdict::Other => {}
                    }
                    continue;
                }
                if end == 0 || crate::timer::cycles() >= end {
                    break;
                }
                spins = spins.wrapping_add(1);
                if spins & 0xFF == 0 {
                    if net_abort() {
                        crate::kprintln!("[net] dns: stopped by the caller");
                        break 'tries;
                    }
                    #[cfg(feature = "pc")]
                    w(NET_BASE, R_QUEUE_NOTIFY, 0);
                }
                core::hint::spin_loop();
            }
        }
        if dropped > 0 {
            crate::kprintln!("[net] dns: {} answers dropped (wrong id, port, source or question)", dropped);
        }
        match answer {
            Some(Some(ip)) => {
                crate::kprintln!("[net] DNS A {}.{}.{}.{} for {}", ip[0], ip[1], ip[2], ip[3], name);
                Some(Some(ip))
            }
            Some(None) => {
                crate::kprintln!("[net] dns: the answer for {} has no A record", name);
                Some(None)
            }
            None => {
                crate::kprintln!("[net] dns: no answer for {} from the name server", name);
                None
            }
        }
    }
}

/// Make sure there is a lease (a DHCP exchange that the stop hook can end), for a caller that needs the name server
/// before it opens a route (Dira's DNS). True with a lease.
#[cfg(feature = "pc")]
pub fn lease_stoppable() -> bool {
    if !net_present() {
        return false;
    }
    // SAFETY: exclusive kernel-context access to the device + rings/buffers.
    unsafe {
        if !DHCP_HAVE {
            rx_reclaim();
            return dhcp_stoppable();
        }
        true
    }
}
// ---------------------------------------------------------------------------
// Dira M3 S3: one TCP connection that lives between a ring-3 process's calls (AFR-0001 7.6, calls 72 to 75;
// DIRA_S3_PLAN.md, architect's verdict 14 Nov). Shared by both arches since S5c (architect's S5c verdict, 15 Nov):
// the route is its one arch part, `route_open` on the PC (the lease, the next hop, ARP) and `route_source` on ARM.
// Built from the proven pieces: `tcp_open` (the handshake), `send_tcp_segment` with the RTO schedule of
// `net_tcp_dial_with`. One connection in all (only Dira dials in v0.5). Every wait asks the stop hook
// (`set_net_abort`); the caller decides whether a stop was a close request or its own deadline. Received bytes are
// copied out of the RX buffer at once: the receive buffer below (eight segments) is the only place they are kept.
// ---------------------------------------------------------------------------
/// An address's class (7.6): bit 0 public, 1 private networks, 2 link-local, 3 this machine (127/8). `None` for 0/8,
/// 224/3 and 255.255.255.255, which no handle reaches. Shared by both arches' dial checks since S5c.
#[cfg(not(feature = "pc"))] pub fn ip_class(ip: [u8; 4]) -> Option<u8> {
    match ip {
        [0, ..] | [224..=255, ..] => None,
        [127, ..] => Some(3),
        [10, ..] | [172, 16..=31, ..] | [192, 168, ..] => Some(1),
        [169, 254, ..] => Some(2),
        _ => Some(0),
    }
}
#[cfg(not(feature = "pc"))] pub const CLASS_NAMES: [&str; 4] = ["public", "private network", "link-local", "this machine"];
/// The most one connection may receive (7.6): past it the connection is reset and the call says E_TOOBIG.
pub const CONN_MAX_IN: u64 = 4 << 20;
/// One segment's payload at MSS 1460: the most one `conn_recv` returns.
pub const CONN_SEG: usize = 1460;
/// Why a connection call failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConnErr {
    /// a route or a connection is already open (one at a time)
    Busy,
    /// no card, no lease, no next hop: the route could not be opened
    NoRoute,
    /// the peer answered the SYN with a reset (nothing listens there)
    Refused,
    /// no answer in time, or the peer stopped acknowledging
    NoReply,
    /// the peer reset the connection
    PeerReset,
    /// past CONN_MAX_IN (the connection was reset)
    TooBig,
    /// the stop hook said stop (a close request, or the caller's deadline)
    Stopped,
    /// no connection is open, or the bytes to send are not 1 to TCP_MAX_PAYLOAD
    NotOpen,
}
struct TcpConn {
    _route: RouteHold,
    ip: [u8; 4],
    sport: u16,
    dport: u16,
    seq: u32,
    ack: u32,
    cur: u16,
    fin: bool,
    total: u64,
    stash_at: usize,
    stash_len: usize,
    /// segments that came ahead of a hole, kept at their place in `CONN_STASH` (within the window): their sequence ranges
    ooo: [(u32, u32); CONN_HOLES],
    nooo: usize,
}

/// How many out-of-order runs the connection remembers (the window is eight segments).
const CONN_HOLES: usize = 8;
static mut TCP_CONN: Option<TcpConn> = None;
/// The open connection's receive buffer (8 * 1460 = 11,680 B), kept in `.bss` outside `Option<TcpConn>` so `conn_dial`
/// never constructs a 23 KiB `Some(TcpConn)` temporary on a ring-3 process's 16 KiB kernel stack.
static mut CONN_STASH: [u8; CONN_BUF] = [0; CONN_BUF];

/// Send one segment of the connection and wait (up to 50 ms) until the card has taken it. All TCP frames are built in
/// the one TX_BUF: the builder writes QEMU's fixed source, then the route's fix-up writes the lease's, so a second
/// segment written while the card still reads the first can leave as a frame from 10.0.2.15 (pc-net3's capture,
/// 14 Nov: four re-ACKs sent back to back). The connection sends in bursts (re-ACKs, an ACK right after data), so it
/// never starts a frame before the card has finished the last one.
unsafe fn conn_tx(dst_ip: &[u8; 4], sport: u16, dport: u16, seq: u32, ack: u32, flags: u8, data: &[u8]) -> usize {
    tx_settle();
    // the window is the receive buffer's free space; with no connection yet (the dial), the whole buffer
    let free = match (*addr_of!(TCP_CONN)).as_ref() {
        Some(c) => CONN_BUF - c.stash_len,
        None => CONN_BUF,
    };
    write_volatile(addr_of_mut!(CONN_ADV), free);
    let n = {
        let _win = WindowGuard::set(free);
        send_tcp_segment(NET_BASE, dst_ip, sport, dport, seq, ack, flags, data)
    };
    tx_settle();
    n
}

/// The open connection (kernel context, one caller at a time).
unsafe fn tcp_conn() -> Option<&'static mut TcpConn> {
    (*addr_of_mut!(TCP_CONN)).as_mut()
}

/// A connection is open.
pub fn conn_open() -> bool { #[cfg(feature = "pc")] return s3_legacy_open();
    // SAFETY: kernel context, a read of the static above.
    unsafe { tcp_conn().is_some() }
}

/// Dial `ip`:`port`: the route (lease, next hop, ARP), then the handshake. Asks the stop hook while it waits.
pub fn conn_dial(ip: [u8; 4], port: u16) -> Result<(), ConnErr> { #[cfg(feature = "pc")] return s3_legacy_dial(ip, port);
    // SAFETY: exclusive kernel-context access to the device, its rings and the network statics.
    unsafe {
        if tcp_conn().is_some() {
            return Err(ConnErr::Busy);
        }
        let route = match conn_route(ip) {
            Ok(r) => r,
            Err(e) => return Err(e),
        };
        let sport: u16 = 41000 + (crate::rng::next_u32() % 20000) as u16;
        let iss = crate::rng::next_u32();
        let opened = {
            let _win = WindowGuard::set(CONN_BUF);
            tcp_open(NET_BASE, &ip, sport, port, iss)
        };
        match opened {
            TcpOpen::Established { our_seq, our_ack, cur } => {
                (*addr_of_mut!(CONN_STASH)).fill(0);
                *addr_of_mut!(TCP_CONN) = Some(TcpConn {
                    _route: route,
                    ip,
                    sport,
                    dport: port,
                    seq: our_seq,
                    ack: our_ack,
                    cur,
                    fin: false,
                    total: 0,
                    stash_at: 0,
                    stash_len: 0,
                    ooo: [(0, 0); CONN_HOLES],
                    nooo: 0,
                });
                Ok(())
            }
            TcpOpen::Refused => Err(ConnErr::Refused),
            TcpOpen::NoReply if net_abort() => Err(ConnErr::Stopped),
            TcpOpen::NoReply => Err(ConnErr::NoReply),
        }
    }
}

/// What one received frame meant to the open connection.
enum ConnSeg {
    /// not ours, or nothing new (an ACK, a duplicate re-ACKed)
    Nothing,
    /// new in-order bytes were added to the receive buffer
    Data,
    /// the peer's FIN, in order (ACKed)
    Fin,
    Reset,
    TooBig,
}

/// Take the next frame from the RX ring, if one is there, and apply it to `c`. `acked` is set when the frame's ACK
/// covers `want` (the sender's wait). New in-order data is added to the receive buffer; the advertised window keeps
/// the sender within its free space, and a segment that still does not fit is left unacknowledged and sent again.
/// A segment that comes ahead of a hole (one lost on the way, pc-dira-net's rtl8139) is kept at its place in the same
/// buffer, within the window, and the ACK moves over it once the hole is filled. Before, it was dropped and re-ACKed,
/// so after the server's fast retransmit every later segment came back one retransmit timeout at a time (1 s, 2 s,
/// 4 s...: big.html took 37 s on rtl, the cloud runner 15 Nov).
unsafe fn conn_step(c: &mut TcpConn, want: u32, acked: &mut bool) -> Option<ConnSeg> {
    if read_volatile(addr_of!(NET_RX_USED.idx)) == c.cur {
        return None;
    }
    let uring = addr_of!(NET_RX_USED.ring) as *const UsedElem;
    let elem = read_volatile(uring.add((c.cur as usize) % QSZ));
    c.cur = c.cur.wrapping_add(1);
    RX_RAW_COUNT += 1;
    let _slot = RxSlot(elem.id);
    let fr = rx_bytes(&elem);
    #[cfg(feature = "pc")]
    if let Some((our_ip, _)) = read_volatile(addr_of!(NET_ROUTE)) {
        arp_answer(fr, &our_ip);
    }
    let Some(s) = parse_tcp(fr) else { return Some(ConnSeg::Nothing) };
    if s.dport != c.sport || s.sport != c.dport || s.src != c.ip {
        return Some(ConnSeg::Nothing);
    }
    RX_COUNT += 1;
    if s.flags & 0x04 != 0 {
        return Some(ConnSeg::Reset);
    }
    if s.flags & 0x10 != 0 && seq_ge(s.ack, want) {
        *acked = true;
    }
    let mut got = ConnSeg::Nothing;
    if s.dlen > 0 {
        let off = s.seq.wrapping_sub(c.ack) as i32;
        let n = s.dlen;
        if off < 0 || off as usize + n > CONN_BUF - c.stash_len {
            // a duplicate, or past the window we gave: say where we are; the peer sends it again
            conn_tx(&c.ip, c.sport, c.dport, c.seq, c.ack, 0x10, &[]);
            return Some(ConnSeg::Nothing);
        }
        let off = off as usize;
        if off > 0 && c.nooo == CONN_HOLES && !c.ooo[..c.nooo].iter().any(|r| r.0 == s.seq) {
            conn_tx(&c.ip, c.sport, c.dport, c.seq, c.ack, 0x10, &[]);
            return Some(ConnSeg::Nothing); // no room to remember another run: the peer sends it again
        }
        let stash = &mut *addr_of_mut!(CONN_STASH);
        if c.stash_at + c.stash_len + off + n > CONN_BUF {
            // room at the front: move the unread bytes, and any runs kept ahead of a hole, there first
            stash.copy_within(c.stash_at..CONN_BUF, 0);
            c.stash_at = 0;
        }
        let at = c.stash_at + c.stash_len + off;
        stash[at..at + n].copy_from_slice(&fr[s.doff..s.doff + n]);
        if off > 0 {
            // ahead of a hole: keep it (once), and say where we are, so the peer resends the hole at once
            if !c.ooo[..c.nooo].iter().any(|r| r.0 == s.seq) {
                c.ooo[c.nooo] = (s.seq, s.seq.wrapping_add(n as u32));
                c.nooo += 1;
            }
            conn_tx(&c.ip, c.sport, c.dport, c.seq, c.ack, 0x10, &[]);
            return Some(ConnSeg::Nothing);
        }
        // in order: the ACK moves over it, then over every kept run the hole was holding back
        let mut end = s.seq.wrapping_add(n as u32);
        loop {
            let mut moved = false;
            let mut k = 0;
            while k < c.nooo {
                let (a, b) = c.ooo[k];
                if seq_ge(end, a) {
                    if seq_ge(b, end) && b != end {
                        end = b;
                    }
                    c.ooo[k] = c.ooo[c.nooo - 1];
                    c.nooo -= 1;
                    moved = true;
                } else {
                    k += 1;
                }
            }
            if !moved {
                break;
            }
        }
        let new = end.wrapping_sub(c.ack) as usize;
        c.total += new as u64;
        if c.total > CONN_MAX_IN {
            return Some(ConnSeg::TooBig);
        }
        c.stash_len += new;
        c.ack = end;
        got = ConnSeg::Data;
    }
    if !c.fin && s.flags & 0x01 != 0 && s.seq.wrapping_add(s.dlen as u32) == c.ack {
        c.fin = true;
        c.ack = c.ack.wrapping_add(1);
        if matches!(got, ConnSeg::Nothing) {
            got = ConnSeg::Fin;
        }
    }
    if !matches!(got, ConnSeg::Nothing) {
        conn_tx(&c.ip, c.sport, c.dport, c.seq, c.ack, 0x10, &[]);
    }
    Some(got)
}

/// Forget the open connection after a reset (sent or received): the route closes with it.
unsafe fn conn_drop() {
    (*addr_of_mut!(CONN_STASH)).fill(0);
    *addr_of_mut!(TCP_CONN) = None;
}

/// Send `data` (1 to TCP_MAX_PAYLOAD bytes) and wait for its ACK, resending on the RTO schedule. Data the peer sends
/// meanwhile goes to the stash for the next `conn_recv`.
pub fn conn_send(data: &[u8]) -> Result<usize, ConnErr> { #[cfg(feature = "pc")] return s3_legacy_send(data);
    // SAFETY: exclusive kernel-context access to the device, its rings and the network statics.
    unsafe {
        let Some(c) = tcp_conn() else { return Err(ConnErr::NotOpen) };
        if data.is_empty() || data.len() > TCP_MAX_PAYLOAD {
            return Err(ConnErr::NotOpen);
        }
        let seq = c.seq;
        if conn_tx(&c.ip, c.sport, c.dport, seq, c.ack, 0x18, data) == 0 {
            return Err(ConnErr::NoReply);
        }
        let want = seq.wrapping_add(data.len() as u32);
        c.seq = want;
        let mut rto_ms = TCP_RTO_MS;
        let mut rto_at = tcp_rto_deadline(rto_ms);
        let mut retx = 0u32;
        let mut acked = false;
        let mut spins = 0u32;
        loop {
            match conn_step(c, want, &mut acked) {
                Some(ConnSeg::Reset) => {
                    conn_drop();
                    return Err(ConnErr::PeerReset);
                }
                Some(ConnSeg::TooBig) => {
                    conn_reset("past 4 MiB");
                    return Err(ConnErr::TooBig);
                }
                Some(_) => {}
                None => {
                    spins = spins.wrapping_add(1);
                    if spins & 0xFF == 0 {
                        #[cfg(feature = "pc")]
                        w(NET_BASE, R_QUEUE_NOTIFY, 0);
                        if net_abort() {
                            return Err(ConnErr::Stopped);
                        }
                    }
                    core::hint::spin_loop();
                }
            }
            if acked {
                return Ok(data.len());
            }
            if rto_at != 0 && crate::timer::cycles() >= rto_at {
                if retx >= TCP_MAX_RETX {
                    crate::kprintln!("[net] conn: {} byte(s) unacknowledged after {} resends", data.len(), retx);
                    conn_reset("the peer is gone");
                    return Err(ConnErr::NoReply);
                }
                retx += 1;
                conn_tx(&c.ip, c.sport, c.dport, seq, c.ack, 0x18, data);
                rto_ms = rto_ms.saturating_mul(2);
                rto_at = tcp_rto_deadline(rto_ms);
            }
        }
    }
}

/// Up to `out.len()` (at most CONN_SEG) received bytes: the stash first, else the next in-order segment. Ok(0): the
/// peer closed. Waits until the stop hook says stop (Err(Stopped)).
pub fn conn_recv(out: &mut [u8]) -> Result<usize, ConnErr> { #[cfg(feature = "pc")] return s3_legacy_recv(out);
    // SAFETY: exclusive kernel-context access to the device, its rings and the network statics.
    unsafe {
        let Some(c) = tcp_conn() else { return Err(ConnErr::NotOpen) };
        let mut spins = 0u32;
        loop {
            if c.stash_len > 0 {
                let n = c.stash_len.min(out.len());
                let stash = &*addr_of!(CONN_STASH);
                out[..n].copy_from_slice(&stash[c.stash_at..c.stash_at + n]);
                c.stash_at += n;
                c.stash_len -= n;
                if c.stash_len == 0 && c.nooo == 0 {
                    c.stash_at = 0; // nothing kept ahead of a hole either: start the buffer again at its front
                }
                // the window we last gave was under two segments and this read made room: say so, or a sender
                // waiting on a small window waits for its persist timer
                if read_volatile(addr_of!(CONN_ADV)) < 2 * 1460 && CONN_BUF - c.stash_len >= 2 * 1460 && !c.fin {
                    conn_tx(&c.ip, c.sport, c.dport, c.seq, c.ack, 0x10, &[]);
                }
                return Ok(n);
            }
            if c.fin {
                return Ok(0);
            }
            let mut acked = false;
            let want = c.seq;
            match conn_step(c, want, &mut acked) {
                Some(ConnSeg::Reset) => {
                    conn_drop();
                    return Err(ConnErr::PeerReset);
                }
                Some(ConnSeg::TooBig) => {
                    conn_reset("past 4 MiB");
                    return Err(ConnErr::TooBig);
                }
                Some(_) => {}
                None => {
                    spins = spins.wrapping_add(1);
                    if spins & 0xFF == 0 {
                        #[cfg(feature = "pc")]
                        w(NET_BASE, R_QUEUE_NOTIFY, 0);
                        if net_abort() {
                            return Err(ConnErr::Stopped);
                        }
                    }
                    core::hint::spin_loop();
                }
            }
        }
    }
}

/// Reset the open connection at once (exit, a stop, the 4 MiB cap): RST|ACK, then the route closes. `why` goes in
/// the line.
pub fn conn_reset(why: &str) { #[cfg(feature = "pc")] { s3_legacy_reset(why); return; }
    // SAFETY: exclusive kernel-context access to the device, its rings and the network statics.
    unsafe {
        let Some(c) = tcp_conn() else { return };
        conn_tx(&c.ip, c.sport, c.dport, c.seq, c.ack, 0x14, &[]);
        tx_settle();
        crate::kprintln!("[net] conn to {}.{}.{}.{}:{} reset ({})", c.ip[0], c.ip[1], c.ip[2], c.ip[3], c.dport, why);
        conn_drop();
    }
}

/// Close the open connection from this end: FIN|ACK, then up to 200 ms for the peer's ACK and FIN; a reset if they
/// do not come. Never waits longer.
pub fn conn_close() { #[cfg(feature = "pc")] { s3_legacy_close(); return; }
    // SAFETY: exclusive kernel-context access to the device, its rings and the network statics.
    unsafe {
        let Some(c) = tcp_conn() else { return };
        c.stash_len = 0; // nothing more is read: unread data is not kept
        let seq = c.seq;
        conn_tx(&c.ip, c.sport, c.dport, seq, c.ack, 0x11, &[]);
        c.seq = seq.wrapping_add(1);
        let t0 = crate::timer::cycles();
        let end = tcp_rto_deadline(200);
        let mut acked = false;
        let want = c.seq;
        let mut spins = 0u32;
        loop {
            match conn_step(c, want, &mut acked) {
                Some(ConnSeg::Reset) => {
                    conn_drop();
                    return;
                }
                Some(ConnSeg::Data) => c.stash_len = 0,
                Some(_) => {}
                None => {
                    spins = spins.wrapping_add(1);
                    if spins & 0xFF == 0 {
                        #[cfg(feature = "pc")]
                        w(NET_BASE, R_QUEUE_NOTIFY, 0);
                    }
                    core::hint::spin_loop();
                }
            }
            if acked && c.fin {
                let ms = crate::timer::cycles().saturating_sub(t0) * 1000 / crate::timer::hz().max(1);
                crate::kprintln!("[net] conn to {}.{}.{}.{}:{} closed in {} ms", c.ip[0], c.ip[1], c.ip[2], c.ip[3], c.dport, ms);
                conn_drop();
                return;
            }
            if end == 0 || crate::timer::cycles() >= end {
                conn_reset("no FIN back in 200 ms");
                return;
            }
        }
    }
}

/// The connection's route on the PC: `route_open` (the lease, the next hop, ARP), held for the connection's life.
#[cfg(feature = "pc")]
unsafe fn conn_route(ip: [u8; 4]) -> Result<RouteHold, ConnErr> {
    let route = match route_open(ip, "[net]", "server") {
        Ok(r) => r,
        Err(RouteErr::Busy) => return Err(ConnErr::Busy),
        Err(e) => {
            // a stop during the route (the caller's deadline, or a close request, which the caller tells apart)
            // is no route too: there was no lease or next hop in the time given
            let why = match e {
                RouteErr::NoCard => "no card",
                RouteErr::NoLease => "no address from the router",
                RouteErr::NoRoute => "no router",
                RouteErr::NoArp(_) => "the next hop did not answer ARP",
                RouteErr::Stopped => "stopped before the route was open",
                RouteErr::Busy => "busy",
            };
            crate::kprintln!(
                "[net] conn: no route to {}.{}.{}.{} ({}; rx used {}, avail {}, frames seen {})",
                ip[0], ip[1], ip[2], ip[3], why,
                read_volatile(addr_of!(NET_RX_USED.idx)),
                read_volatile(addr_of!(NET_RX_AVAIL.idx)),
                RX_RAW_COUNT
            );
            return Err(ConnErr::NoRoute);
        }
    };
    Ok(route)
}

/// ARM's route (architect's S5c point 2): one function that returns (our address, the next hop's MAC, the name server).
/// QEMU's user network today (10.0.2.15, the gateway 10.0.2.2's MAC by ARP, the name server 10.0.2.3); a Pi's DHCP lease
/// plugs in here later without touching the connection code.
#[cfg(not(feature = "pc"))]
pub fn route_source() -> Option<([u8; 4], [u8; 6], [u8; 4])> {
    if !net_present() {
        return None;
    }
    // SAFETY: exclusive kernel-context access to the device, its rings and the gateway statics.
    unsafe {
        if !GW_KNOWN {
            net_arp_probe();
        }
        if !GW_KNOWN {
            return None;
        }
        Some(([10, 0, 2, 15], read_volatile(addr_of!(GW_MAC)), [10, 0, 2, 3]))
    }
}

/// On ARM the route holds nothing to give back (QEMU's fixed plan).
#[cfg(not(feature = "pc"))]
struct RouteHold;

#[cfg(not(feature = "pc"))]
unsafe fn conn_route(ip: [u8; 4]) -> Result<RouteHold, ConnErr> {
    if route_source().is_none() {
        crate::kprintln!("[net] conn: no route to {}.{}.{}.{} (no card, or the gateway did not answer ARP)", ip[0], ip[1], ip[2], ip[3]);
        return Err(ConnErr::NoRoute);
    }
    Ok(RouteHold)
}

/// Why ARM's checked DNS refused (architect's S5c point 3).
#[cfg(not(feature = "pc"))]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DnsErr {
    /// no card, or the gateway did not answer ARP
    NoRoute,
    /// no healthy entropy source for the id and port (no virtio-rng): never a fixed id
    NoEntropy,
    /// not a name this stack asks about
    BadName,
    /// no checked answer (none, a stop, or no A record)
    NoAnswer,
}

/// ARM's DNS for ring-3 processes: QEMU's name server through `route_source`, the id and port from the entropy source
/// (`fill_secret`: refused with NoEntropy when no strong source is healthy, as the mesh's keys are), believed only if
/// the answer passes `dnscheck::check`.
#[cfg(not(feature = "pc"))]
pub fn dns_a_checked(name: &str) -> Result<[u8; 4], DnsErr> {
    let mut q = [0u8; 260];
    if crate::dnscheck::question(name, &mut q).is_none() {
        return Err(DnsErr::BadName);
    }
    let (our_ip, mac, server) = route_source().ok_or(DnsErr::NoRoute)?;
    let mut r = [0u8; 4];
    if crate::rng::fill_secret(&mut r).is_err() {
        crate::kprintln!("[net] dns: refused, no healthy entropy source for the id and port (attach virtio-rng)");
        return Err(DnsErr::NoEntropy);
    }
    let id = u16::from_le_bytes([r[0], r[1]]);
    let port = crate::dnscheck::PORT_LO + (u16::from_le_bytes([r[2], r[3]]) % 16384);
    dns_ask(name, our_ip, mac, server, id, port).ok_or(DnsErr::NoAnswer)
}

// ---------------------------------------------------------------------------
// AfriHost SC-8a (AFR-0001 7.9): PC-only shared inbound TCP listener, accepted
// server connection, and UDP socket engine. Ring 0 handles wire framing and
// per-socket queues only; HTTP and DNS wire parsing run strictly in ring 3.
// ---------------------------------------------------------------------------

#[cfg(feature = "pc")]
pub const SRV_MAX_LISTENERS: usize = 12;
#[cfg(feature = "pc")]
const SRV_MAX_CONNS: usize = 20;
#[cfg(feature = "pc")]
const SRV_CONN_RX_CAP: usize = 9216;
#[cfg(feature = "pc")]
const SRV_MAX_UDP: usize = 4;
#[cfg(feature = "pc")]
const SRV_UDP_Q: usize = 4;

#[cfg(feature = "pc")]
#[derive(Clone, Copy)]
struct SrvListener {
    used: bool,
    id: u32,
    port: u16,
}

#[cfg(feature = "pc")]
impl SrvListener {
    const fn empty() -> Self {
        Self { used: false, id: 0, port: 0 }
    }
}

#[cfg(feature = "pc")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum SrvTcpState {
    Free,
    SynRcvd,
    Established,
}

#[cfg(feature = "pc")]
#[derive(Clone, Copy)]
struct SrvConn {
    state: SrvTcpState,
    id: u32,
    listener_id: u32,
    accepted: bool,
    local_port: u16,
    local_ip: [u8; 4],
    vlan_id: u16,
    peer_ip: [u8; 4],
    peer_port: u16,
    peer_mac: [u8; 6],
    out_if: u8,
    seq: u32,
    acked_seq: u32,
    ack: u32,
    peer_fin: bool,
    peer_rst: bool,
    loopback_s3_id: u32,
    syn_cycles: u64,
    rx_len: usize,
    rx_buf: [u8; SRV_CONN_RX_CAP],
}

#[cfg(feature = "pc")]
impl SrvConn {
    const fn empty() -> Self {
        Self {
            state: SrvTcpState::Free,
            id: 0,
            listener_id: 0,
            accepted: false,
            local_port: 0,
            local_ip: [0; 4],
            vlan_id: 0,
            peer_ip: [0; 4],
            peer_port: 0,
            peer_mac: [0; 6],
            out_if: 0,
            seq: 0,
            acked_seq: 0,
            ack: 0,
            peer_fin: false,
            peer_rst: false,
            loopback_s3_id: 0,
            syn_cycles: 0,
            rx_len: 0,
            rx_buf: [0; SRV_CONN_RX_CAP],
        }
    }

    fn clear(&mut self) {
        self.state = SrvTcpState::Free;
        self.id = 0;
        self.listener_id = 0;
        self.accepted = false;
        self.local_port = 0;
        self.local_ip = [0; 4];
        self.vlan_id = 0;
        self.peer_ip = [0; 4];
        self.peer_port = 0;
        self.peer_mac = [0; 6];
        self.out_if = 0;
        self.seq = 0;
        self.acked_seq = 0;
        self.ack = 0;
        self.peer_fin = false;
        self.peer_rst = false;
        self.loopback_s3_id = 0;
        self.syn_cycles = 0;
        self.rx_len = 0;
    }
}

#[cfg(feature = "pc")]
#[derive(Clone, Copy)]
struct SrvUdpPacket {
    src_ip: [u8; 4],
    src_port: u16,
    vlan_id: u16,
    in_if: u8,
    raw_len: usize,
    data: [u8; 512],
}

#[cfg(feature = "pc")]
impl SrvUdpPacket {
    const fn empty() -> Self {
        Self { src_ip: [0; 4], src_port: 0, vlan_id: 0, in_if: 0, raw_len: 0, data: [0; 512] }
    }
}

#[cfg(feature = "pc")]
#[derive(Clone, Copy)]
struct SrvUdpSock {
    used: bool,
    inbound_responder: bool,
    lan_only: bool,
    id: u32,
    port: u16,
    q_len: usize,
    q: [SrvUdpPacket; SRV_UDP_Q],
}

#[cfg(feature = "pc")]
impl SrvUdpSock {
    const fn empty() -> Self {
        Self { used: false, inbound_responder: false, lan_only: false, id: 0, port: 0, q_len: 0, q: [SrvUdpPacket::empty(); SRV_UDP_Q] }
    }
}

#[cfg(feature = "pc")]
struct SrvEngine {
    rx_active: bool,
    next_id: u32,
    listeners: [SrvListener; SRV_MAX_LISTENERS],
    conns: [SrvConn; SRV_MAX_CONNS],
    udps: [SrvUdpSock; SRV_MAX_UDP],
}

#[cfg(feature = "pc")]
impl SrvEngine {
    const fn new() -> Self {
        Self {
            rx_active: false,
            next_id: 1,
            listeners: [SrvListener::empty(); SRV_MAX_LISTENERS],
            conns: [SrvConn::empty(); SRV_MAX_CONNS],
            udps: [SrvUdpSock::empty(); SRV_MAX_UDP],
        }
    }
}

#[cfg(feature = "pc")]
static mut SRV_ENG: SrvEngine = SrvEngine::new();

#[cfg(feature = "pc")]
unsafe fn srv_our_ip() -> [u8; 4] {
    if let Some(ip) = afrilink_active_wan_ip() {
        return ip;
    }
    if DHCP_HAVE && DHCP_IP != [0; 4] {
        DHCP_IP
    } else if let Some(s) = crate::nic::slot(0) {
        if s.ip != [0; 4] { s.ip } else { [10, 0, 2, 15] }
    } else {
        [10, 0, 2, 15]
    }
}

#[cfg(feature = "pc")]
unsafe fn srv_sync_active(eng: &mut SrvEngine) {
    let any = eng.listeners.iter().any(|l| l.used)
        || eng.conns.iter().any(|c| c.state != SrvTcpState::Free)
        || eng.udps.iter().any(|u| u.used);
    eng.rx_active = any;
    rx_demux_sync_active();
}

#[cfg(feature = "pc")]
static mut TX_PKT_SCRATCH: [u8; 1536] = [0u8; 1536];

#[cfg(feature = "pc")]
fn eth_insert_vlan(buf: &mut [u8], len: usize, vlan_id: u16) -> usize {
    if vlan_id <= 1 || vlan_id > 4094 || len < 14 || len + 4 > buf.len() {
        return len;
    }
    buf.copy_within(12..len, 16);
    let tci = vlan_id.to_be_bytes();
    buf[12] = 0x81;
    buf[13] = 0x00;
    buf[14] = tci[0];
    buf[15] = tci[1];
    len + 4
}

#[cfg(feature = "pc")]
fn eth_strip_vlan_inplace(buf: &mut [u8], len: usize) -> usize {
    if len >= 18 && buf[12] == 0x81 && buf[13] == 0x00 {
        buf.copy_within(16..len, 12);
        return len - 4;
    }
    len
}

#[cfg(feature = "pc")]
unsafe fn srv_send_tcp(
    out_if: usize,
    our_ip: &[u8; 4],
    dst_mac: &[u8; 6],
    dst_ip: &[u8; 4],
    sport: u16,
    dport: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    win: usize,
    data: &[u8],
) {
    srv_send_tcp_vlan(out_if, 0, our_ip, dst_mac, dst_ip, sport, dport, seq, ack, flags, win, data);
}

#[cfg(feature = "pc")]
unsafe fn srv_send_tcp_vlan(
    out_if: usize,
    vlan_id: u16,
    our_ip: &[u8; 4],
    dst_mac: &[u8; 6],
    dst_ip: &[u8; 4],
    sport: u16,
    dport: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    win: usize,
    data: &[u8],
) {
    tx_settle();
    let ap_sta = vlan_id <= 1 && afrispot_ap_has_sta(dst_mac);
    let out_if = if out_if < crate::nic::count() { out_if } else { afrilink_active_wan_if() };
    let smac = if ap_sta && crate::nic::slot(out_if).is_none_or(|s| s.zone != crate::nic::NicZone::Lan) {
        afrispot_ap_bssid().unwrap_or_else(|| if_mac_of(out_if))
    } else {
        if_mac_of(out_if)
    };
    let buf = &mut *addr_of_mut!(TX_PKT_SCRATCH);
    let _win = WindowGuard::set(win);
    let len = build_tcp_frame_seg(buf, dst_mac, &smac, dst_ip, sport, dport, seq, ack, flags, CONN_SEG, data);
    if len == 0 {
        return;
    }
    set_window(&mut buf[..len]);
    let len = if flags & 0x02 != 0 { add_mss(buf, len) } else { len };
    if *our_ip != [10, 0, 2, 15] {
        set_src_ip(&mut buf[..len], our_ip);
    }
    let len = eth_insert_vlan(buf, len, vlan_id);
    if ap_sta && afrispot_ap_tx_if_match(dst_mac, &buf[..len]) {
        return;
    }
    tx_via_sqm_or_raw(out_if, &buf[..len]);
}

#[cfg(feature = "pc")]
fn srv_build_udp_eth(
    f: &mut [u8; 18 + 20 + 8 + 512],
    vlan_id: u16,
    src_mac: &[u8; 6],
    our_ip: &[u8; 4],
    dst_mac: &[u8; 6],
    dst_ip: &[u8; 4],
    sport: u16,
    dport: u16,
    data: &[u8],
) -> Option<usize> {
    if data.len() > 512 {
        return None;
    }
    let udp_len = 8 + data.len();
    let ip_total = 20 + udp_len;
    let frame_len = 14 + ip_total;
    f[0..6].copy_from_slice(dst_mac);
    f[6..12].copy_from_slice(src_mac);
    f[12] = 0x08;
    f[13] = 0x00;

    let mut ip = [0u8; 20];
    ip[0] = 0x45;
    ip[2] = (ip_total >> 8) as u8;
    ip[3] = ip_total as u8;
    ip[8] = 64;
    ip[9] = 17;
    ip[12..16].copy_from_slice(our_ip);
    ip[16..20].copy_from_slice(dst_ip);
    let ipck = inet_checksum(&ip);
    ip[10] = (ipck >> 8) as u8;
    ip[11] = ipck as u8;
    f[14..34].copy_from_slice(&ip);

    let mut udp = [0u8; 8];
    udp[0..2].copy_from_slice(&sport.to_be_bytes());
    udp[2..4].copy_from_slice(&dport.to_be_bytes());
    udp[4..6].copy_from_slice(&(udp_len as u16).to_be_bytes());

    let mut pseudo = [0u8; 12];
    pseudo[0..4].copy_from_slice(our_ip);
    pseudo[4..8].copy_from_slice(dst_ip);
    pseudo[9] = 17;
    pseudo[10..12].copy_from_slice(&(udp_len as u16).to_be_bytes());
    let mut sum = inet_sum_add(0, &pseudo);
    sum = inet_sum_add(sum, &udp);
    sum = inet_sum_add(sum, data);
    let mut uck = inet_sum_fold(sum);
    if uck == 0 {
        uck = 0xFFFF;
    }
    udp[6..8].copy_from_slice(&uck.to_be_bytes());
    f[34..42].copy_from_slice(&udp);
    f[42..42 + data.len()].copy_from_slice(data);
    Some(eth_insert_vlan(f, frame_len, vlan_id))
}

#[cfg(feature = "pc")]
unsafe fn srv_send_udp_ap_only(
    vlan_id: u16,
    our_ip: &[u8; 4],
    dst_mac: &[u8; 6],
    dst_ip: &[u8; 4],
    sport: u16,
    dport: u16,
    data: &[u8],
) -> bool {
    if vlan_id > 1 {
        return false;
    }
    let Some(bssid) = afrispot_ap_bssid() else {
        return false;
    };
    let mut f = [0u8; 18 + 20 + 8 + 512];
    let Some(tx_len) = srv_build_udp_eth(&mut f, vlan_id, &bssid, our_ip, dst_mac, dst_ip, sport, dport, data) else {
        return false;
    };
    afrispot_ap_tx_eth(&f[..tx_len])
}

#[cfg(feature = "pc")]
unsafe fn srv_send_udp_frame(
    out_if: usize,
    our_ip: &[u8; 4],
    dst_mac: &[u8; 6],
    dst_ip: &[u8; 4],
    sport: u16,
    dport: u16,
    data: &[u8],
) -> bool {
    srv_send_udp_frame_vlan(out_if, 0, our_ip, dst_mac, dst_ip, sport, dport, data)
}

#[cfg(feature = "pc")]
unsafe fn srv_send_udp_frame_vlan(
    out_if: usize,
    vlan_id: u16,
    our_ip: &[u8; 4],
    dst_mac: &[u8; 6],
    dst_ip: &[u8; 4],
    sport: u16,
    dport: u16,
    data: &[u8],
) -> bool {
    if data.len() > 512 {
        return false;
    }
    tx_settle();
    let out_if = if out_if < crate::nic::count() { out_if } else { afrilink_active_wan_if() };
    let mut f = [0u8; 18 + 20 + 8 + 512];
    let me = if_mac_of(out_if);
    let Some(tx_len) = srv_build_udp_eth(&mut f, vlan_id, &me, our_ip, dst_mac, dst_ip, sport, dport, data) else {
        return false;
    };
    if vlan_id <= 1 && (dst_mac == &[0xFF; 6] || afrispot_ap_has_sta(dst_mac)) {
        let _ = afrispot_ap_tx_eth(&f[..tx_len]);
    }
    tx_via_sqm_or_raw(out_if, &f[..tx_len]);
    true
}

/// Drain pending RX frames into all active listeners, server/outbound sockets, and forwarded interfaces
/// through the single-pass `NET_RX_USED` RX demuxer.
#[cfg(feature = "pc")]
pub fn srv_pump() {
    rx_demux_pump();
}

#[cfg(feature = "pc")]
#[inline(never)]
unsafe fn srv_handle_tcp_rx(eng: &mut SrvEngine, in_if: usize, vlan_id: u16, our_ip: &[u8; 4], src_mac: &[u8; 6], fr: &[u8], s: &Seg) {
    if let Some(c) = eng.conns.iter_mut().find(|c| {
        c.state != SrvTcpState::Free && c.loopback_s3_id == 0 && c.local_port == s.dport && c.peer_ip == s.src && c.peer_port == s.sport
    }) {
        RX_COUNT += 1;
        c.peer_mac = *src_mac;
        c.out_if = in_if as u8;
        let reply_ip = if c.local_ip != [0; 4] { c.local_ip } else { *our_ip };
        if s.flags & 0x04 != 0 {
            c.peer_rst = true;
            return;
        }
        if c.state == SrvTcpState::SynRcvd {
            if s.flags & 0x02 != 0 && s.flags & 0x10 == 0 {
                let iss = c.seq.wrapping_sub(1);
                srv_send_tcp_vlan(c.out_if as usize, c.vlan_id, &reply_ip, &c.peer_mac, &c.peer_ip, c.local_port, c.peer_port, iss, c.ack, 0x12, SRV_CONN_RX_CAP, &[]);
                return;
            }
            if s.flags & 0x10 != 0 && s.ack == c.seq {
                c.state = SrvTcpState::Established;
                c.acked_seq = s.ack;
            } else {
                return;
            }
        }
        if c.state == SrvTcpState::Established {
            if s.flags & 0x10 != 0 && seq_ge(s.ack, c.acked_seq) {
                c.acked_seq = s.ack;
            }
            if s.dlen > 0 {
                if s.seq == c.ack {
                    let avail = SRV_CONN_RX_CAP.saturating_sub(c.rx_len).min(s.dlen);
                    if avail > 0 {
                        c.rx_buf[c.rx_len..c.rx_len + avail].copy_from_slice(&fr[s.doff..s.doff + avail]);
                        c.rx_len += avail;
                        c.ack = c.ack.wrapping_add(avail as u32);
                    }
                    let win = SRV_CONN_RX_CAP.saturating_sub(c.rx_len);
                    srv_send_tcp_vlan(c.out_if as usize, c.vlan_id, &reply_ip, &c.peer_mac, &c.peer_ip, c.local_port, c.peer_port, c.seq, c.ack, 0x10, win, &[]);
                } else {
                    let win = SRV_CONN_RX_CAP.saturating_sub(c.rx_len);
                    srv_send_tcp_vlan(c.out_if as usize, c.vlan_id, &reply_ip, &c.peer_mac, &c.peer_ip, c.local_port, c.peer_port, c.seq, c.ack, 0x10, win, &[]);
                }
            }
            if !c.peer_fin && (s.flags & 0x01) != 0 && s.seq.wrapping_add(s.dlen as u32) == c.ack {
                c.peer_fin = true;
                c.ack = c.ack.wrapping_add(1);
                let win = SRV_CONN_RX_CAP.saturating_sub(c.rx_len);
                srv_send_tcp_vlan(c.out_if as usize, c.vlan_id, &reply_ip, &c.peer_mac, &c.peer_ip, c.local_port, c.peer_port, c.seq, c.ack, 0x10, win, &[]);
            }
        }
        return;
    }

    if s.flags & 0x02 != 0 && s.flags & 0x10 == 0 {
        let Some(lid) = eng.listeners.iter().find(|l| l.used && l.port == s.dport).map(|l| l.id) else {
            return;
        };
        let now = crate::timer::cycles();
        let slot_idx = if let Some(idx) = eng.conns.iter().position(|c| c.state == SrvTcpState::Free) {
            idx
        } else {
            let mut best: Option<(usize, u64)> = None;
            for (idx, c) in eng.conns.iter().enumerate() {
                if c.state == SrvTcpState::SynRcvd && c.listener_id == lid {
                    let age = now.wrapping_sub(c.syn_cycles);
                    if best.map_or(true, |(_, max_age)| age > max_age) {
                        best = Some((idx, age));
                    }
                }
            }
            let Some((idx, _)) = best else {
                return;
            };
            idx
        };
        let c = &mut eng.conns[slot_idx];
        RX_COUNT += 1;
        let iss = crate::rng::next_u32();
        let id = eng.next_id;
        eng.next_id = eng.next_id.wrapping_add(1);
        c.clear();
        c.state = SrvTcpState::SynRcvd;
        c.id = id;
        c.listener_id = lid;
        c.local_port = s.dport;
        c.local_ip = *our_ip;
        c.vlan_id = vlan_id;
        c.peer_ip = s.src;
        c.peer_port = s.sport;
        c.peer_mac = *src_mac;
        c.out_if = in_if as u8;
        c.seq = iss.wrapping_add(1);
        c.acked_seq = iss;
        c.ack = s.seq.wrapping_add(1);
        c.syn_cycles = now;
        srv_send_tcp_vlan(c.out_if as usize, c.vlan_id, &c.local_ip, &c.peer_mac, &c.peer_ip, c.local_port, c.peer_port, iss, c.ack, 0x12, SRV_CONN_RX_CAP, &[]);
    }
}

#[cfg(feature = "pc")]
pub fn srv_listen(port: u16) -> Result<u32, i32> {
    if port == 0 {
        return Err(-5); // E_INVAL
    }
    // SAFETY: single-core trap context.
    unsafe {
        let eng = &mut *addr_of_mut!(SRV_ENG);
        if eng.listeners.iter().any(|l| l.used && l.port == port) {
            return Err(-7); // E_WOULDBLOCK
        }
        let Some(slot) = eng.listeners.iter_mut().find(|l| !l.used) else {
            return Err(-6); // E_NOMEM
        };
        let id = eng.next_id;
        eng.next_id = eng.next_id.wrapping_add(1);
        *slot = SrvListener { used: true, id, port };
        srv_sync_active(eng);
        Ok(id)
    }
}

#[cfg(feature = "pc")]
pub fn srv_close_listener(id: u32) {
    // SAFETY: single-core trap context.
    unsafe {
        let eng = &mut *addr_of_mut!(SRV_ENG);
        for l in &mut eng.listeners {
            if l.used && l.id == id {
                *l = SrvListener::empty();
            }
        }
        for c in &mut eng.conns {
            if c.state != SrvTcpState::Free && c.listener_id == id && !c.accepted {
                if c.loopback_s3_id != 0 {
                    let s3_id = c.loopback_s3_id;
                    if let Some(s3_eng) = (*addr_of_mut!(S3_ENG)).as_deref_mut() {
                        if let Some(s3c) = s3_eng.find_mut(s3_id) {
                            s3c.peer_rst = true;
                            s3c.loopback_srv_id = 0;
                        }
                    }
                }
                c.clear();
            }
        }
        srv_sync_active(eng);
    }
}

#[cfg(feature = "pc")]
pub fn srv_try_accept(listener_id: u32) -> Result<Option<(u32, [u8; 4], u16)>, i32> {
    let has_nic = net_present() || crate::nic::count() > 0;
    if has_nic {
        srv_pump();
    }
    // SAFETY: single-core trap context.
    unsafe {
        let eng = &mut *addr_of_mut!(SRV_ENG);
        if !eng.listeners.iter().any(|l| l.used && l.id == listener_id) {
            return Err(-2); // E_BADHANDLE
        }
        for c in &mut eng.conns {
            if c.state == SrvTcpState::Established && c.listener_id == listener_id && !c.accepted {
                c.accepted = true;
                return Ok(Some((c.id, c.peer_ip, c.peer_port)));
            }
        }
        Ok(None)
    }
}

#[cfg(feature = "pc")]
pub fn srv_conn_send_chunked(id: u32, data: &[u8]) -> Result<usize, ConnErr> {
    if data.is_empty() || data.len() > TCP_SEND_MAX {
        return Err(ConnErr::TooBig);
    }
    let mss = unsafe {
        let eng = &*addr_of!(SRV_ENG);
        let c_opt = eng.conns.iter().find(|c| c.state == SrvTcpState::Established && c.id == id);
        let out_if = c_opt.map_or(0, |c| c.out_if as usize);
        if c_opt.is_some_and(|c| crate::afrivpn::noise_should_encap(c.peer_ip)) {
            1360
        } else if afrilink_is_pppoe(out_if) {
            1452
        } else {
            CONN_SEG
        }
    };
    let mut off = 0usize;
    while off < data.len() {
        let end = (off + mss).min(data.len());
        match srv_conn_send_seg(id, &data[off..end]) {
            Ok(sent) => off += sent,
            Err(e) => {
                if off > 0 {
                    return Ok(off);
                }
                return Err(e);
            }
        }
    }
    Ok(off)
}

#[cfg(feature = "pc")]
pub fn srv_conn_send(id: u32, data: &[u8]) -> Result<usize, ConnErr> {
    if data.is_empty() || data.len() > TCP_MAX_PAYLOAD {
        return Err(ConnErr::TooBig);
    }
    srv_conn_send_seg(id, data)
}

#[cfg(feature = "pc")]
fn srv_conn_send_seg(id: u32, data: &[u8]) -> Result<usize, ConnErr> {
    if data.is_empty() || data.len() > CONN_SEG {
        return Err(ConnErr::TooBig);
    }
    // SAFETY: single-core trap context.
    unsafe {
        let eng = &mut *addr_of_mut!(SRV_ENG);
        let Some(idx) = eng.conns.iter().position(|c| c.state == SrvTcpState::Established && c.id == id) else {
            return Err(ConnErr::NotOpen);
        };
        if eng.conns[idx].loopback_s3_id != 0 || eng.conns[idx].peer_ip == [127, 0, 0, 1] {
            let s3_id = eng.conns[idx].loopback_s3_id;
            if s3_id == 0 || eng.conns[idx].peer_rst || eng.conns[idx].peer_fin {
                if eng.conns[idx].peer_rst {
                    eng.conns[idx].clear();
                    srv_sync_active(eng);
                }
                return Err(ConnErr::PeerReset);
            }
            let Some(s3_eng) = (*addr_of_mut!(S3_ENG)).as_deref_mut() else {
                return Err(ConnErr::PeerReset);
            };
            let Some(s3c) = s3_eng.find_mut(s3_id) else {
                return Err(ConnErr::PeerReset);
            };
            if s3c.stash.len() < CONN_BUF && s3c.stash.try_reserve(CONN_BUF - s3c.stash.len()).is_ok() {
                s3c.stash.resize(CONN_BUF, 0);
            }
            if s3c.stash.len() < CONN_BUF {
                return Err(ConnErr::Busy);
            }
            if s3c.stash.len() - s3c.stash_len < data.len() {
                return Err(ConnErr::Busy);
            }
            if s3c.stash_at + s3c.stash_len + data.len() > s3c.stash.len() {
                s3c.stash.copy_within(s3c.stash_at..s3c.stash_at + s3c.stash_len, 0);
                s3c.stash_at = 0;
            }
            let at = s3c.stash_at + s3c.stash_len;
            s3c.stash[at..at + data.len()].copy_from_slice(data);
            s3c.stash_len += data.len();
            return Ok(data.len());
        }
    }
    if !net_present() && crate::nic::count() == 0 {
        return Err(ConnErr::NoRoute);
    }
    srv_pump();
    // SAFETY: single-core trap context.
    unsafe {
        let eng = &mut *addr_of_mut!(SRV_ENG);
        let Some(idx) = eng.conns.iter().position(|c| c.state == SrvTcpState::Established && c.id == id) else {
            return Err(ConnErr::NotOpen);
        };
        if eng.conns[idx].peer_rst {
            eng.conns[idx].state = SrvTcpState::Free;
            srv_sync_active(eng);
            return Err(ConnErr::PeerReset);
        }
        let (our_ip, vlan_id, out_if, peer_mac, peer_ip, lport, pport, seq, ack, win) = {
            let c = &mut eng.conns[idx];
            let s = c.seq;
            c.seq = s.wrapping_add(data.len() as u32);
            let lip = if c.local_ip != [0; 4] { c.local_ip } else { srv_our_ip() };
            (lip, c.vlan_id, c.out_if as usize, c.peer_mac, c.peer_ip, c.local_port, c.peer_port, s, c.ack, SRV_CONN_RX_CAP.saturating_sub(c.rx_len))
        };
        let want = seq.wrapping_add(data.len() as u32);
        srv_send_tcp_vlan(out_if, vlan_id, &our_ip, &peer_mac, &peer_ip, lport, pport, seq, ack, 0x18, win, data);

        let mut rto_ms = TCP_RTO_MS;
        let mut rto_at = tcp_rto_deadline(rto_ms);
        let mut retx = 0u32;
        let mut spins = 0u32;
        loop {
            srv_pump();
            let c = &mut eng.conns[idx];
            if c.peer_rst {
                c.clear();
                srv_sync_active(eng);
                return Err(ConnErr::PeerReset);
            }
            if seq_ge(c.acked_seq, want) {
                return Ok(data.len());
            }
            if rto_at != 0 && crate::timer::cycles() >= rto_at {
                if retx >= TCP_MAX_RETX {
                    srv_send_tcp_vlan(c.out_if as usize, c.vlan_id, &our_ip, &c.peer_mac, &c.peer_ip, c.local_port, c.peer_port, c.seq, c.ack, 0x14, 0, &[]);
                    c.clear();
                    srv_sync_active(eng);
                    return Err(ConnErr::NoReply);
                }
                retx += 1;
                let win = SRV_CONN_RX_CAP.saturating_sub(c.rx_len);
                srv_send_tcp_vlan(c.out_if as usize, c.vlan_id, &our_ip, &c.peer_mac, &c.peer_ip, c.local_port, c.peer_port, seq, c.ack, 0x18, win, data);
                rto_ms = rto_ms.saturating_mul(2);
                rto_at = tcp_rto_deadline(rto_ms);
            }
            if spins & 0xFF == 0 {
                if net_abort() {
                    return Err(ConnErr::Stopped);
                }
                if net_present() {
                    w(NET_BASE, R_QUEUE_NOTIFY, 0);
                }
            }
            spins = spins.wrapping_add(1);
            core::hint::spin_loop();
        }
    }
}

#[cfg(feature = "pc")]
pub fn srv_conn_try_recv(id: u32, out: &mut [u8]) -> Result<Option<usize>, ConnErr> {
    // SAFETY: single-core trap context.
    unsafe {
        let eng = &mut *addr_of_mut!(SRV_ENG);
        let is_lb = eng.conns.iter().any(|c| {
            c.state == SrvTcpState::Established && c.id == id && (c.loopback_s3_id != 0 || c.peer_ip == [127, 0, 0, 1])
        });
        if !is_lb && !net_present() && crate::nic::count() == 0 {
            return Err(ConnErr::NoRoute);
        }
        if !is_lb && (net_present() || crate::nic::count() > 0) {
            srv_pump();
        }
        let Some(c) = eng.conns.iter_mut().find(|c| c.state == SrvTcpState::Established && c.id == id) else {
            return Err(ConnErr::NotOpen);
        };
        if c.rx_len > 0 {
            let n = c.rx_len.min(out.len());
            out[..n].copy_from_slice(&c.rx_buf[..n]);
            if n < c.rx_len {
                c.rx_buf.copy_within(n..c.rx_len, 0);
            }
            c.rx_len -= n;
            return Ok(Some(n));
        }
        if c.peer_rst {
            c.state = SrvTcpState::Free;
            srv_sync_active(eng);
            return Err(ConnErr::PeerReset);
        }
        if c.peer_fin {
            return Ok(Some(0));
        }
        Ok(None)
    }
}

#[cfg(feature = "pc")]
pub fn srv_close_conn(id: u32, reset: bool) {
    // SAFETY: single-core trap context.
    unsafe {
        let eng = &mut *addr_of_mut!(SRV_ENG);
        let Some(idx) = eng.conns.iter().position(|c| c.state != SrvTcpState::Free && c.id == id) else {
            return;
        };
        if eng.conns[idx].loopback_s3_id != 0 || eng.conns[idx].peer_ip == [127, 0, 0, 1] {
            let s3_id = eng.conns[idx].loopback_s3_id;
            if s3_id != 0 {
                if let Some(s3_eng) = (*addr_of_mut!(S3_ENG)).as_deref_mut() {
                    if let Some(s3c) = s3_eng.find_mut(s3_id) {
                        if reset {
                            s3c.peer_rst = true;
                        } else {
                            s3c.peer_fin = true;
                        }
                        s3c.loopback_srv_id = 0;
                    }
                }
            }
            eng.conns[idx].clear();
            srv_sync_active(eng);
            return;
        }
        if (net_present() || crate::nic::count() > 0) && eng.conns[idx].state == SrvTcpState::Established && !eng.conns[idx].peer_rst {
            let c = &mut eng.conns[idx];
            let our_ip = if c.local_ip != [0; 4] { c.local_ip } else { srv_our_ip() };
            if reset {
                srv_send_tcp_vlan(c.out_if as usize, c.vlan_id, &our_ip, &c.peer_mac, &c.peer_ip, c.local_port, c.peer_port, c.seq, c.ack, 0x14, 0, &[]);
            } else {
                let seq = c.seq;
                c.seq = seq.wrapping_add(1);
                srv_send_tcp_vlan(c.out_if as usize, c.vlan_id, &our_ip, &c.peer_mac, &c.peer_ip, c.local_port, c.peer_port, seq, c.ack, 0x11, 0, &[]);
                tx_settle();
                let end = tcp_rto_deadline(80);
                let mut spins = 0u32;
                while end != 0 && crate::timer::cycles() < end {
                    srv_pump();
                    let cc = &eng.conns[idx];
                    if cc.peer_rst || (cc.peer_fin && seq_ge(cc.acked_seq, cc.seq)) {
                        break;
                    }
                    if spins & 0xFF == 0 && net_abort() {
                        break;
                    }
                    spins = spins.wrapping_add(1);
                    core::hint::spin_loop();
                }
            }
        }
        eng.conns[idx].clear();
        srv_sync_active(eng);
    }
}

#[cfg(feature = "pc")]
pub fn srv_udp_bind(port: u16) -> Result<u32, i32> {
    srv_udp_bind_with_role(port, false)
}

#[cfg(feature = "pc")]
pub fn srv_udp_bind_with_role(port: u16, inbound_responder: bool) -> Result<u32, i32> {
    srv_udp_bind_opts(port, inbound_responder, false)
}

#[cfg(feature = "pc")]
pub fn srv_udp_bind_lan(port: u16) -> Result<u32, i32> {
    srv_udp_bind_opts(port, false, true)
}

#[cfg(feature = "pc")]
pub fn srv_udp_bind_cluster(port: u16, lan_only: bool) -> Result<u32, i32> {
    srv_udp_bind_opts(port, true, lan_only)
}

#[cfg(feature = "pc")]
fn lan_out_if_for(dst_ip: [u8; 4]) -> Option<(usize, [u8; 4], [u8; 4])> {
    for i in 0..crate::nic::count() {
        let Some(sl) = crate::nic::slot(i) else { continue };
        if sl.zone != crate::nic::NicZone::Lan || sl.ip == [0; 4] || sl.mask == [0; 4] {
            continue;
        }
        if (0..4).all(|k| (dst_ip[k] & sl.mask[k]) == (sl.ip[k] & sl.mask[k])) {
            return Some((i, sl.ip, sl.mask));
        }
    }
    None
}

#[cfg(feature = "pc")]
pub fn is_lan_directed_broadcast(ip: [u8; 4]) -> bool {
    if ip_class(ip) != Some(1) {
        return false;
    }
    for i in 0..crate::nic::count() {
        let Some(sl) = crate::nic::slot(i) else { continue };
        if sl.zone != crate::nic::NicZone::Lan || sl.ip == [0; 4] || sl.mask == [0; 4] || sl.mask == [255; 4] {
            continue;
        }
        if (0..4).all(|k| (ip[k] & sl.mask[k]) == (sl.ip[k] & sl.mask[k]) && (ip[k] & !sl.mask[k]) == !sl.mask[k]) {
            return true;
        }
    }
    false
}

#[cfg(feature = "pc")]
pub fn net_local_ip_info() -> ([u8; 4], [u8; 4], [u8; 4], u32) {
    // SAFETY: single-core trap/kernel context.
    unsafe {
        let mut wan_up = net_present() && (DHCP_HAVE || afrilink_enabled());
        for i in 0..crate::nic::count() {
            if let Some(sl) = crate::nic::slot(i) {
                if sl.zone == crate::nic::NicZone::Wan && sl.ip != [0; 4] {
                    wan_up = true;
                }
            }
        }
        let mut lan_idx = None;
        for i in 0..crate::nic::count() {
            if let Some(sl) = crate::nic::slot(i) {
                if sl.zone == crate::nic::NicZone::Lan && sl.ip != [0; 4] {
                    lan_idx = Some((sl.ip, sl.mask));
                    break;
                }
            }
        }
        if let Some((ip, mask)) = lan_idx {
            let flags = 1u32 | if wan_up { 2 } else { 0 };
            let gw = if DHCP_GW != [0; 4] { DHCP_GW } else { ip };
            return (ip, mask, gw, flags);
        }
        let ip = srv_our_ip();
        let mask = if DHCP_MASK != [0; 4] {
            DHCP_MASK
        } else if let Some(s) = crate::nic::slot(0) {
            s.mask
        } else {
            [255, 255, 255, 0]
        };
        let gw = DHCP_GW;
        let lan_link = u32::from(crate::nic::find_by_zone(crate::nic::NicZone::Lan).is_some() || ip != [0; 4]);
        let flags = lan_link | if wan_up { 2 } else { 0 };
        (ip, mask, gw, flags)
    }
}

#[cfg(feature = "pc")]
fn srv_udp_bind_opts(port: u16, inbound_responder: bool, lan_only: bool) -> Result<u32, i32> {
    if port == 0 {
        return Err(-5); // E_INVAL
    }
    // SAFETY: single-core trap context.
    unsafe {
        let eng = &mut *addr_of_mut!(SRV_ENG);
        if eng.udps.iter().any(|u| u.used && u.port == port) {
            return Err(-7); // E_WOULDBLOCK
        }
        let Some(slot) = eng.udps.iter_mut().find(|u| !u.used) else {
            return Err(-6); // E_NOMEM
        };
        let id = eng.next_id;
        eng.next_id = eng.next_id.wrapping_add(1);
        *slot = SrvUdpSock { used: true, inbound_responder, lan_only, id, port, q_len: 0, q: [SrvUdpPacket::empty(); SRV_UDP_Q] };
        srv_sync_active(eng);
        Ok(id)
    }
}

#[cfg(feature = "pc")]
pub fn srv_close_udp(id: u32) {
    // SAFETY: single-core trap context.
    unsafe {
        let eng = &mut *addr_of_mut!(SRV_ENG);
        for u in &mut eng.udps {
            if u.used && u.id == id {
                *u = SrvUdpSock::empty();
            }
        }
        srv_sync_active(eng);
    }
}

#[cfg(feature = "pc")]
pub fn srv_udp_try_recv(id: u32, out: &mut [u8]) -> Result<Option<(usize, [u8; 4], u16)>, i32> {
    Ok(srv_udp_try_recv_vlan(id, out)?.map(|(n, ip, port, _)| (n, ip, port)))
}

#[cfg(feature = "pc")]
pub fn srv_udp_try_recv_vlan(id: u32, out: &mut [u8]) -> Result<Option<(usize, [u8; 4], u16, u16)>, i32> {
    if !net_present() && crate::nic::count() == 0 {
        return Err(-11); // E_NOROUTE
    }
    srv_pump();
    // SAFETY: single-core trap context.
    unsafe {
        let eng = &mut *addr_of_mut!(SRV_ENG);
        let Some(u) = eng.udps.iter_mut().find(|u| u.used && u.id == id) else {
            return Err(-2); // E_BADHANDLE
        };
        if u.q_len == 0 {
            return Ok(None);
        }
        let front = u.q[0];
        if u.q_len > 1 {
            u.q.copy_within(1..u.q_len, 0);
        }
        u.q_len -= 1;
        if front.raw_len > out.len() {
            return Err(-9); // E_TOOBIG
        }
        out[..front.raw_len].copy_from_slice(&front.data[..front.raw_len]);
        Ok(Some((front.raw_len, front.src_ip, front.src_port, front.vlan_id)))
    }
}

#[cfg(feature = "pc")]
pub fn srv_udp_send_lan_vlan(
    id: u32,
    dst_ip: [u8; 4],
    dst_port: u16,
    vlan_id: u16,
    data: &[u8],
) -> Result<usize, i32> {
    if !net_present() && crate::nic::count() == 0 && !unsafe { afrispot_ap_active() } {
        return Err(-11); // E_NOROUTE
    }
    if dst_port == 0 || data.is_empty() || data.len() > 512 || vlan_id > 4094 {
        return Err(-5); // E_INVAL
    }
    let allowed_ip = dst_ip == [255, 255, 255, 255] || ip_class(dst_ip) == Some(1);
    if !allowed_ip {
        return Err(-1); // E_PERM
    }
    // SAFETY: single-core trap context.
    unsafe {
        let lport = {
            let eng = &*addr_of!(SRV_ENG);
            let Some(u) = eng.udps.iter().find(|u| u.used && u.id == id) else {
                return Err(-2); // E_BADHANDLE
            };
            u.port
        };
        let gw_ip = match vlan_id {
            20 => [192, 168, 60, 1],
            30 => [192, 168, 70, 1],
            _ => crate::nic::find_by_zone(crate::nic::NicZone::Lan)
                .and_then(crate::nic::slot)
                .map(|s| if s.ip != [0; 4] { s.ip } else { [192, 168, 50, 1] })
                .unwrap_or([192, 168, 50, 1]),
        };
        if dst_ip == [255, 255, 255, 255] {
            let mut sent_wired = false;
            for if_idx in 0..crate::nic::count() {
                if let Some(sl) = crate::nic::slot(if_idx) {
                    if sl.zone == crate::nic::NicZone::Lan {
                        if srv_send_udp_frame_vlan(if_idx, vlan_id, &gw_ip, &[0xFF; 6], &dst_ip, lport, dst_port, data) {
                            sent_wired = true;
                        }
                    }
                }
            }
            let sent_ap = if !sent_wired && vlan_id <= 1 && afrispot_ap_active() {
                srv_send_udp_ap_only(vlan_id, &gw_ip, &[0xFF; 6], &dst_ip, lport, dst_port, data)
            } else {
                false
            };
            return if sent_wired || sent_ap { Ok(data.len()) } else { Err(-11) };
        }
        let Some((lmac, lif, _)) = lan_arp_get_full_vlan(&dst_ip, vlan_id) else {
            return Err(-11); // E_NOROUTE
        };
        let is_wired_lan = crate::nic::slot(lif as usize).is_some_and(|sl| sl.zone == crate::nic::NicZone::Lan);
        if is_wired_lan {
            if srv_send_udp_frame_vlan(lif as usize, vlan_id, &gw_ip, &lmac, &dst_ip, lport, dst_port, data) {
                Ok(data.len())
            } else {
                Err(-5)
            }
        } else if vlan_id <= 1 && afrispot_ap_has_sta(&lmac) {
            if srv_send_udp_ap_only(vlan_id, &gw_ip, &lmac, &dst_ip, lport, dst_port, data) {
                Ok(data.len())
            } else {
                Err(-5)
            }
        } else if crate::nic::slot(lif as usize).is_some() {
            Err(-1)
        } else {
            Err(-11)
        }
    }
}

#[cfg(feature = "pc")]
pub fn srv_udp_send_to(id: u32, dst_ip: [u8; 4], dst_port: u16, data: &[u8]) -> Result<usize, i32> {
    if crate::afrivpn::killswitch_blocks_egress(dst_ip, false, false) {
        return Err(-11); // E_NOROUTE
    }
    if !net_present() && crate::nic::count() == 0 && !unsafe { afrispot_ap_active() } {
        return Err(-11); // E_NOROUTE
    }
    if dst_port == 0 || data.is_empty() || data.len() > 512 {
        return Err(-5); // E_INVAL
    }
    // SAFETY: single-core trap context.
    unsafe {
        let (lport, lan_only) = {
            let eng = &*addr_of!(SRV_ENG);
            let Some(u) = eng.udps.iter().find(|u| u.used && u.id == id) else {
                return Err(-2); // E_BADHANDLE
            };
            (u.port, u.lan_only)
        };
        let is_bcast = dst_ip == [255, 255, 255, 255] || is_lan_directed_broadcast(dst_ip);
        if lport == 51821 && dst_port == 51821 && is_bcast {
            let mut sent_any = false;
            for if_idx in 0..crate::nic::count() {
                let Some(sl) = crate::nic::slot(if_idx) else { continue };
                if sl.zone != crate::nic::NicZone::Lan {
                    continue;
                }
                if dst_ip != [255, 255, 255, 255] && sl.mask != [0; 4] && sl.ip != [0; 4] {
                    if !(0..4).all(|k| (dst_ip[k] & sl.mask[k]) == (sl.ip[k] & sl.mask[k])) {
                        continue;
                    }
                }
                let our_ip = if sl.ip != [0; 4] {
                    sl.ip
                } else if DHCP_HAVE && DHCP_IP != [0; 4] {
                    DHCP_IP
                } else {
                    [192, 168, 50, 1]
                };
                if srv_send_udp_frame_vlan(if_idx, 0, &our_ip, &[0xFF; 6], &dst_ip, lport, dst_port, data) {
                    sent_any = true;
                }
            }
            return if sent_any { Ok(data.len()) } else { Err(-11) };
        }
        let arp_hit = if afrispot_enabled() && dst_ip[0] == 192 && dst_ip[1] == 168 && dst_ip[2] == 60 {
            lan_arp_get_full_vlan(&dst_ip, 20)
        } else if afrispot_enabled() && dst_ip[0] == 192 && dst_ip[1] == 168 && dst_ip[2] == 70 {
            lan_arp_get_full_vlan(&dst_ip, 30)
        } else {
            lan_arp_get_full_vlan(&dst_ip, 0).or_else(|| lan_arp_get_full_vlan(&dst_ip, 10))
        };
        if let Some((lmac, lif, lvlan)) = arp_hit {
            if let Some(sl) = crate::nic::slot(lif as usize) {
                if sl.zone == crate::nic::NicZone::Lan {
                    let our_ip = match lvlan {
                        20 => [192, 168, 60, 1],
                        30 => [192, 168, 70, 1],
                        _ => if sl.ip != [0; 4] { sl.ip } else { srv_our_ip() },
                    };
                    return if srv_send_udp_frame_vlan(lif as usize, lvlan, &our_ip, &lmac, &dst_ip, lport, dst_port, data) {
                        Ok(data.len())
                    } else {
                        Err(-5)
                    };
                }
            } else if lvlan <= 1 && afrispot_ap_has_sta(&lmac) {
                let our_ip = [192, 168, 50, 1];
                return if srv_send_udp_ap_only(lvlan, &our_ip, &lmac, &dst_ip, lport, dst_port, data) {
                    Ok(data.len())
                } else {
                    Err(-5)
                };
            }
        }
        if let Some((lif, our_ip, _)) = lan_out_if_for(dst_ip) {
            let Some(lmac) = s3_arp_resolve_on(lif, &dst_ip, &our_ip) else {
                return Err(if net_abort() { -10 } else { -11 });
            };
            lan_arp_put_vlan(dst_ip, lmac, lif as u8, 0);
            return if srv_send_udp_frame_vlan(lif, 0, &our_ip, &lmac, &dst_ip, lport, dst_port, data) {
                Ok(data.len())
            } else {
                Err(-5)
            };
        }
        if lan_only {
            return Err(-1); // E_PERM (LanOnly refused non-LAN target)
        }
        let out_if = afrilink_out_if_for(dst_ip);
        let (our_ip, mask, gw) = afrilink_route_cfg(out_if).unwrap_or_else(|| (srv_our_ip(), DHCP_MASK, DHCP_GW));
        let hop = if mask != [0; 4] {
            let on_link = (0..4).all(|i| dst_ip[i] & mask[i] == our_ip[i] & mask[i]);
            if on_link { dst_ip } else { gw }
        } else {
            dst_ip
        };
        let dst_mac = if let Some(m) = afrilink_resolve_mac(out_if, dst_ip) {
            m
        } else {
            if hop == [0; 4] {
                return Err(-11); // E_NOROUTE
            }
            match s3_arp_resolve_on(out_if, &hop, &our_ip) {
                Some(m) => m,
                None if net_abort() => return Err(-10), // E_CANCELED
                None => return Err(-11),                // E_NOROUTE
            }
        };
        if srv_send_udp_frame(out_if, &our_ip, &dst_mac, &dst_ip, lport, dst_port, data) {
            Ok(data.len())
        } else {
            Err(-5)
        }
    }
}

#[cfg(feature = "pc")]
pub fn srv_stats() -> (usize, usize, usize) {
    // SAFETY: single-core kernel context.
    unsafe {
        let eng = &*addr_of!(SRV_ENG);
        (
            eng.listeners.iter().filter(|l| l.used).count(),
            eng.conns.iter().filter(|c| c.state != SrvTcpState::Free).count(),
            eng.udps.iter().filter(|u| u.used).count(),
        )
    }
}

// ---------------------------------------------------------------------------
// AfriWall SC-10a (AFR-0001 7.6 & 7.9): PC 5-class IP classifier (bit 4 CGNAT)
// and lazy-allocated stateful firewall / SYN-cookie / AfriRoute NAT hook.
// ---------------------------------------------------------------------------

#[cfg(feature = "pc")]
pub fn ip_class(ip: [u8; 4]) -> Option<u8> {
    match ip {
        [0, ..] | [224..=255, ..] => None,
        [127, ..] => Some(3),
        [10, ..] | [172, 16..=31, ..] | [192, 168, ..] => Some(1),
        [169, 254, ..] => Some(2),
        [100, 64..=127, ..] => Some(4),
        _ => Some(0),
    }
}

#[cfg(feature = "pc")]
pub const CLASS_NAMES: [&str; 5] = [
    "public",
    "private network",
    "link-local",
    "this machine",
    "carrier nat",
];

#[cfg(feature = "pc")]
static mut AFRIWALL: Option<alloc::boxed::Box<crate::afriwall::AfriWall>> = None;

#[cfg(feature = "pc")]
#[derive(Clone, Copy)]
enum AfriWallWanAction {
    Pass,
    Drop,
    SynCookieAck(u32),
}

#[cfg(feature = "pc")]
pub fn afriwall_enabled() -> bool {
    // SAFETY: single-core kernel context.
    unsafe { (*addr_of!(AFRIWALL)).as_ref().is_some_and(|fw| fw.enabled) }
}

#[cfg(feature = "pc")]
static MESH_LISTEN_4401: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

#[cfg(feature = "pc")]
struct MeshServeGuard(bool);

#[cfg(feature = "pc")]
impl MeshServeGuard {
    fn enter(port: u16) -> Self {
        if port == 4401 {
            MESH_LISTEN_4401.store(true, core::sync::atomic::Ordering::Release);
            unsafe {
                if let Some(ref mut fw) = *addr_of_mut!(AFRIWALL) {
                    afriwall_sync_services(fw, &*addr_of!(SRV_ENG), srv_our_ip());
                }
            }
            Self(true)
        } else {
            Self(false)
        }
    }
}

#[cfg(feature = "pc")]
impl Drop for MeshServeGuard {
    fn drop(&mut self) {
        if self.0 {
            MESH_LISTEN_4401.store(false, core::sync::atomic::Ordering::Release);
            unsafe {
                if let Some(ref mut fw) = *addr_of_mut!(AFRIWALL) {
                    afriwall_sync_services(fw, &*addr_of!(SRV_ENG), srv_our_ip());
                }
            }
        }
    }
}

#[cfg(feature = "pc")]
#[inline(never)]
unsafe fn afriwall_sync_services(fw: &mut crate::afriwall::AfriWall, eng: &SrvEngine, our_ip: [u8; 4]) {
    fw.wan_ip = our_ip;
    fw.clear_local_services();
    for l in &eng.listeners {
        if l.used {
            fw.set_local_service(crate::afriwall::PROTO_TCP, l.port, true);
        }
    }
    for u in &eng.udps {
        if u.used && u.inbound_responder {
            fw.set_local_service(crate::afriwall::PROTO_UDP, u.port, true);
        }
    }
    if MESH_LISTEN_4401.load(core::sync::atomic::Ordering::Acquire) {
        fw.set_local_service(crate::afriwall::PROTO_TCP, 4401, true);
    }
}

#[cfg(feature = "pc")]
pub fn afriwall_enable() -> bool {
    let mut secret = [0u8; 16];
    if crate::rng::fill_secret(&mut secret).is_err() {
        crate::drbg::wipe(&mut secret);
        crate::kprintln!("[afriwall] enable refused: RNG NoStrongSource (fail-closed)");
        return false;
    }
    let now_s = (crate::timer::monotonic_ns() / 1_000_000_000) as u32;
    // SAFETY: single-core kernel shell/trap context.
    unsafe {
        let our_ip = srv_our_ip();
        if let Some(ref mut fw) = *addr_of_mut!(AFRIWALL) {
            fw.enabled = true;
            fw.syn_keys.rotate(&secret, now_s);
            crate::drbg::wipe(&mut secret);
            afriwall_sync_services(fw, &*addr_of!(SRV_ENG), our_ip);
            crate::kprintln!(
                "[afriwall] enabled (wan {}.{}.{}.{}, lan_gw 192.168.50.1)",
                our_ip[0], our_ip[1], our_ip[2], our_ip[3]
            );
            return true;
        }
        let Some(fw) = crate::afriwall::AfriWall::try_new(
            our_ip,
            [192, 168, 50, 1],
            [192, 168, 50, 0],
            [255, 255, 255, 0],
        ) else {
            crate::drbg::wipe(&mut secret);
            crate::kprintln!("[afriwall] enable failed: out of heap memory");
            return false;
        };
        let mut boxed = alloc::boxed::Box::new(fw);
        boxed.syn_keys.rotate(&secret, now_s);
        crate::drbg::wipe(&mut secret);
        afriwall_sync_services(&mut boxed, &*addr_of!(SRV_ENG), our_ip);
        if let Some(w) = crate::nic::find_by_zone(crate::nic::NicZone::Wan) {
            boxed.wan_if = w as u8;
        }
        if let Some(l) = crate::nic::find_by_zone(crate::nic::NicZone::Lan) {
            boxed.lan_if = l as u8;
            if let Some(s) = crate::nic::slot(l) {
                if s.ip != [0; 4] && s.mask != [0; 4] {
                    boxed.lan_gw_ip = s.ip;
                    boxed.lan_mask = s.mask;
                    boxed.lan_net = [s.ip[0] & s.mask[0], s.ip[1] & s.mask[1], s.ip[2] & s.mask[2], s.ip[3] & s.mask[3]];
                }
            }
        }
        *addr_of_mut!(AFRIWALL) = Some(boxed);
        crate::kprintln!(
            "[afriwall] enabled (wan {}.{}.{}.{}, lan_gw 192.168.50.1, conntrack 4096)",
            our_ip[0], our_ip[1], our_ip[2], our_ip[3]
        );
        true
    }
}

#[cfg(feature = "pc")]
pub fn afriwall_disable() {
    // SAFETY: single-core kernel context.
    unsafe {
        if let Some(ref mut fw) = *addr_of_mut!(AFRIWALL) {
            fw.syn_keys.wipe_all();
            fw.enabled = false;
        }
        *addr_of_mut!(AFRIWALL) = None;
    }
    crate::kprintln!("[afriwall] disabled (conntrack freed, keys wiped)");
}

#[cfg(feature = "pc")]
pub fn afriwall_rotate_key() -> bool {
    let mut secret = [0u8; 16];
    if crate::rng::fill_secret(&mut secret).is_err() {
        crate::drbg::wipe(&mut secret);
        crate::kprintln!("[afriwall] key rotation refused: RNG NoStrongSource (fail-closed)");
        return false;
    }
    let now_s = (crate::timer::monotonic_ns() / 1_000_000_000) as u32;
    // SAFETY: single-core kernel context.
    unsafe {
        if let Some(ref mut fw) = *addr_of_mut!(AFRIWALL) {
            fw.syn_keys.rotate(&secret, now_s);
            crate::drbg::wipe(&mut secret);
            crate::kprintln!("[afriwall] SYN-cookie key rotated (old slot overwritten)");
            return true;
        }
    }
    crate::drbg::wipe(&mut secret);
    crate::kprintln!("[afriwall] not enabled");
    false
}

#[cfg(feature = "pc")]
pub fn afriwall_allows_egress(dst_ip: [u8; 4], dst_port: u16, proto: u8) -> bool {
    if dst_ip == [127, 0, 0, 1] {
        return true;
    }
    // SAFETY: single-core kernel context.
    unsafe {
        let Some(ref fw) = *addr_of!(AFRIWALL) else {
            return true;
        };
        if !fw.enabled {
            return true;
        }
        fw.lan_egress.allows(dst_ip, dst_port, proto)
    }
}

#[cfg(feature = "pc")]
fn afriwall_parse_ip(s: &str) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut parts = s.split('.');
    for slot in &mut out {
        let seg = parts.next()?;
        if seg.is_empty() {
            return None;
        }
        let val: u16 = seg.parse().ok()?;
        if val > 255 {
            return None;
        }
        *slot = val as u8;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(out)
}

#[cfg(feature = "pc")]
fn afriwall_parse_cidr(s: &str) -> Option<([u8; 4], u8)> {
    if let Some((ip_str, p_str)) = s.split_once('/') {
        let ip = afriwall_parse_ip(ip_str)?;
        let prefix: u8 = p_str.parse().ok()?;
        if prefix > 32 {
            return None;
        }
        Some((ip, prefix))
    } else {
        Some((afriwall_parse_ip(s)?, 32))
    }
}

#[cfg(feature = "pc")]
pub fn afriwall_set_rule(args: &str) -> bool {
    let mut w = args.split_whitespace();
    let Some(cmd) = w.next() else {
        crate::kprintln!("usage: afriwall rule offline|lan-only|full-wan|allow <ip/prefix> [port]");
        return false;
    };
    // SAFETY: single-core kernel context.
    unsafe {
        let Some(ref mut fw) = *addr_of_mut!(AFRIWALL) else {
            crate::kprintln!("[afriwall] rule refused: firewall not enabled (run: afriwall enable)");
            return false;
        };
        match cmd {
            "offline" => {
                fw.lan_egress = crate::afriwall::EgressPolicy::Offline;
                crate::kprintln!("[afriwall] lan_egress = Offline");
                true
            }
            "lan-only" => {
                fw.lan_egress = crate::afriwall::EgressPolicy::LanOnly;
                crate::kprintln!("[afriwall] lan_egress = LanOnly (blocks WAN & CGNAT 100.64.0.0/10)");
                true
            }
            "full-wan" => {
                fw.lan_egress = crate::afriwall::EgressPolicy::FullWan;
                crate::kprintln!("[afriwall] lan_egress = FullWan");
                true
            }
            "allow" => {
                let Some(cidr_s) = w.next() else {
                    crate::kprintln!("usage: afriwall rule allow <ip/prefix> [port]");
                    return false;
                };
                let Some((net, prefix)) = afriwall_parse_cidr(cidr_s) else {
                    crate::kprintln!("[afriwall] bad CIDR: {}", cidr_s);
                    return false;
                };
                let port: u16 = match w.next() {
                    Some(ps) => match ps.parse::<u16>() {
                        Ok(v) => v,
                        Err(_) => {
                            crate::kprintln!("[afriwall] bad port: {}", ps);
                            return false;
                        }
                    },
                    None => 0,
                };
                let (pmin, pmax) = if port == 0 { (0, u16::MAX) } else { (port, port) };
                let rule = crate::afriwall::CidrRule::new(
                    net,
                    prefix,
                    pmin,
                    pmax,
                    crate::afriwall::PROTO_MASK_TCP | crate::afriwall::PROTO_MASK_UDP,
                );
                match fw.lan_egress {
                    crate::afriwall::EgressPolicy::AllowlistCidrs { ref mut count, ref mut rules } => {
                        if (*count as usize) >= crate::afriwall::MAX_CIDR_RULES {
                            crate::kprintln!("[afriwall] allowlist full");
                            return false;
                        }
                        rules[*count as usize] = rule;
                        *count += 1;
                    }
                    _ => {
                        fw.lan_egress = crate::afriwall::EgressPolicy::allowlist(&[rule]);
                    }
                }
                crate::kprintln!(
                    "[afriwall] lan_egress AllowlistCidrs added {}.{}.{}.{}/{} port {}",
                    net[0], net[1], net[2], net[3], prefix, port
                );
                true
            }
            _ => {
                crate::kprintln!("usage: afriwall rule offline|lan-only|full-wan|allow <ip/prefix> [port]");
                false
            }
        }
    }
}

#[cfg(feature = "pc")]
pub fn afriwall_dnat_cmd(args: &str) -> bool {
    let mut w = args.split_whitespace();
    let (Some(proto_s), Some(wp_s), Some(lip_s), Some(lp_s)) = (w.next(), w.next(), w.next(), w.next()) else {
        crate::kprintln!("usage: afriwall dnat tcp|udp <wan_port> <lan_ip> <lan_port>");
        return false;
    };
    let proto = match proto_s {
        "tcp" => crate::afriwall::PROTO_TCP,
        "udp" => crate::afriwall::PROTO_UDP,
        _ => {
            crate::kprintln!("[afriwall] dnat proto must be tcp or udp");
            return false;
        }
    };
    let Ok(wan_port) = wp_s.parse::<u16>() else {
        crate::kprintln!("[afriwall] invalid wan_port");
        return false;
    };
    let Some(lan_ip) = afriwall_parse_ip(lip_s) else {
        crate::kprintln!("[afriwall] invalid lan_ip");
        return false;
    };
    let Ok(lan_port) = lp_s.parse::<u16>() else {
        crate::kprintln!("[afriwall] invalid lan_port");
        return false;
    };
    // SAFETY: single-core kernel context.
    unsafe {
        let Some(ref mut fw) = *addr_of_mut!(AFRIWALL) else {
            crate::kprintln!("[afriwall] dnat refused: firewall not enabled");
            return false;
        };
        if fw.add_dnat(proto, wan_port, lan_ip, lan_port) {
            crate::kprintln!(
                "[afriwall] dnat {} :{} -> {}.{}.{}.{}:{}",
                proto_s, wan_port, lan_ip[0], lan_ip[1], lan_ip[2], lan_ip[3], lan_port
            );
            true
        } else {
            crate::kprintln!("[afriwall] dnat table full or invalid port");
            false
        }
    }
}

#[cfg(feature = "pc")]
pub fn afriwall_status() {
    // SAFETY: single-core kernel context.
    unsafe {
        let Some(ref fw) = *addr_of!(AFRIWALL) else {
            crate::kprintln!("[afriwall] status: disabled (conntrack 0 B allocated)");
            return;
        };
        let pol = match fw.lan_egress {
            crate::afriwall::EgressPolicy::Offline => "Offline",
            crate::afriwall::EgressPolicy::LanOnly => "LanOnly",
            crate::afriwall::EgressPolicy::AllowlistCidrs { .. } => "AllowlistCidrs",
            crate::afriwall::EgressPolicy::FullWan => "FullWan",
        };
        crate::kprintln!(
            "[afriwall] status: enabled wan={}.{}.{}.{} lan_gw={}.{}.{}.{} policy={}",
            fw.wan_ip[0], fw.wan_ip[1], fw.wan_ip[2], fw.wan_ip[3],
            fw.lan_gw_ip[0], fw.lan_gw_ip[1], fw.lan_gw_ip[2], fw.lan_gw_ip[3],
            pol
        );
        crate::kprintln!(
            "[afriwall] ct: active={}/{} evicted={} halfopen_evicted={} last_probes={}",
            fw.conntrack.active_count,
            crate::afriwall::MAX_CONNTRACK,
            fw.conntrack.evicted_total,
            fw.conntrack.evicted_halfopen,
            fw.conntrack.last_probe_steps
        );
        crate::kprintln!(
            "[afriwall] pkts: in={} local={} fwd={} syn_cookies={}/{}",
            fw.stats.packets_in,
            fw.stats.packets_pass_local,
            fw.stats.packets_forward,
            fw.stats.syn_cookies_sent,
            fw.stats.syn_cookies_ok
        );
        crate::kprintln!(
            "[afriwall] drops: bcp38={} deny={} rate={} egress={} malformed={} ttl={} nosrc={} nat={}/{}/{}",
            fw.stats.drop_bcp38,
            fw.stats.drop_default_deny,
            fw.stats.drop_rate_limited,
            fw.stats.drop_egress_denied,
            fw.stats.drop_malformed,
            fw.stats.drop_ttl_expired,
            fw.stats.drop_syn_nosource,
            fw.stats.nat_snat,
            fw.stats.nat_dnat,
            fw.stats.nat_hairpin
        );
    }
}

#[cfg(feature = "pc")]
unsafe fn afriwall_filter_wan(
    eng: &SrvEngine,
    our_ip: &[u8; 4],
    src_mac: &[u8; 6],
    fr: &[u8],
) -> AfriWallWanAction {
    let Some(ref mut fw) = *addr_of_mut!(AFRIWALL) else {
        return AfriWallWanAction::Pass;
    };
    if !fw.enabled {
        return AfriWallWanAction::Pass;
    }
    afriwall_sync_services(fw, eng, *our_ip);
    let now_ns = crate::timer::monotonic_ns();
    let now_ms = now_ns / 1_000_000;
    let now_s = (now_ns / 1_000_000_000) as u32;
    match fw.eval_packet(crate::afriwall::Zone::Wan, fr, now_ms, now_s) {
        crate::afriwall::AfriWallVerdict::PassLocal => AfriWallWanAction::Pass,
        crate::afriwall::AfriWallVerdict::SendSynCookie { seq, ack, src_ip: _, dst_ip, sport, dport } => {
            srv_send_tcp(afrilink_active_wan_if(), our_ip, src_mac, &dst_ip, sport, dport, seq, ack, 0x12, SRV_CONN_RX_CAP, &[]);
            AfriWallWanAction::Drop
        }
        crate::afriwall::AfriWallVerdict::SynCookieAckValid => {
            let Some(s) = parse_tcp(fr) else {
                return AfriWallWanAction::Drop;
            };
            let Some(lid) = eng.listeners.iter().find(|l| l.used && l.port == s.dport).map(|l| l.id) else {
                return AfriWallWanAction::Drop;
            };
            AfriWallWanAction::SynCookieAck(lid)
        }
        crate::afriwall::AfriWallVerdict::Drop(_)
        | crate::afriwall::AfriWallVerdict::NatRewrite(_)
        | crate::afriwall::AfriWallVerdict::Forward { .. } => AfriWallWanAction::Drop,
    }
}

#[cfg(feature = "pc")]
#[inline(never)]
unsafe fn afriwall_promote_syn_cookie(
    eng: &mut SrvEngine,
    in_if: usize,
    our_ip: &[u8; 4],
    src_mac: &[u8; 6],
    lid: u32,
    s: &Seg,
) {
    if eng.conns.iter().any(|c| {
        c.state != SrvTcpState::Free && c.local_port == s.dport && c.peer_ip == s.src && c.peer_port == s.sport
    }) {
        return;
    }
    let slot_idx = if let Some(idx) = eng.conns.iter().position(|c| c.state == SrvTcpState::Free) {
        idx
    } else if let Some(idx) = eng.conns.iter().position(|c| c.state == SrvTcpState::SynRcvd && c.listener_id == lid) {
        idx
    } else if let Some(idx) = eng.conns.iter().position(|c| c.state == SrvTcpState::SynRcvd) {
        idx
    } else {
        return;
    };
    let id = eng.next_id;
    eng.next_id = eng.next_id.wrapping_add(1);
    let c = &mut eng.conns[slot_idx];
    c.clear();
    c.state = SrvTcpState::Established;
    c.id = id;
    c.listener_id = lid;
    c.local_port = s.dport;
    c.local_ip = *our_ip;
    c.vlan_id = 0;
    c.peer_ip = s.src;
    c.peer_port = s.sport;
    c.peer_mac = *src_mac;
    c.out_if = in_if as u8;
    c.seq = s.ack;
    c.acked_seq = s.ack;
    c.ack = s.seq;
    RX_COUNT += 1;
    if let Some(ref mut fw) = *addr_of_mut!(AFRIWALL) {
        let now_s = (crate::timer::monotonic_ns() / 1_000_000_000) as u32;
        let mut e = crate::afriwall::ConntrackEntry::empty();
        e.proto = crate::afriwall::PROTO_TCP;
        e.in_zone = crate::afriwall::Zone::Wan as u8;
        e.out_zone = crate::afriwall::Zone::Loopback as u8;
        e.orig_src_ip = s.src;
        e.orig_dst_ip = *our_ip;
        e.orig_sport = s.sport;
        e.orig_dport = s.dport;
        e.reply_src_ip = *our_ip;
        e.reply_dst_ip = s.src;
        e.reply_sport = s.dport;
        e.reply_dport = s.sport;
        e.state = crate::afriwall::ConnState::Established;
        e.out_if = 0;
        fw.conntrack.insert(e, now_s);
    }
}

#[cfg(feature = "pc")]
fn afriwall_build_test_frame(
    buf: &mut [u8],
    vlan: Option<u16>,
    ttl: u8,
    proto: u8,
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    sport: u16,
    dport: u16,
    tcp_flags: u8,
    seq: u32,
    ack: u32,
    payload: &[u8],
) -> usize {
    let l4_hdr = if proto == crate::afriwall::PROTO_TCP { 20 } else { 8 };
    let l4_len = l4_hdr + payload.len();
    let ip_total = 20 + l4_len;
    let eth_hlen = if vlan.is_some() { 18 } else { 14 };
    let total = eth_hlen + ip_total;
    if buf.len() < total {
        return 0;
    }
    for b in &mut buf[..total] {
        *b = 0;
    }
    buf[0..6].copy_from_slice(&[0x52, 0x54, 0x00, 0x11, 0x22, 0x33]);
    buf[6..12].copy_from_slice(&[0x52, 0x55, 0x00, 0x44, 0x55, 0x66]);
    if let Some(vid) = vlan {
        buf[12..14].copy_from_slice(&0x8100u16.to_be_bytes());
        buf[14..16].copy_from_slice(&(vid & 0x0FFF).to_be_bytes());
        buf[16..18].copy_from_slice(&0x0800u16.to_be_bytes());
    } else {
        buf[12..14].copy_from_slice(&0x0800u16.to_be_bytes());
    }
    let ip = eth_hlen;
    buf[ip] = 0x45;
    buf[ip + 2..ip + 4].copy_from_slice(&(ip_total as u16).to_be_bytes());
    buf[ip + 8] = ttl;
    buf[ip + 9] = proto;
    buf[ip + 12..ip + 16].copy_from_slice(&src_ip);
    buf[ip + 16..ip + 20].copy_from_slice(&dst_ip);
    let ipck = crate::afriwall::inet_checksum(&buf[ip..ip + 20]);
    buf[ip + 10..ip + 12].copy_from_slice(&ipck.to_be_bytes());

    let l4 = ip + 20;
    buf[l4..l4 + 2].copy_from_slice(&sport.to_be_bytes());
    buf[l4 + 2..l4 + 4].copy_from_slice(&dport.to_be_bytes());
    let mut pseudo = [0u8; 12];
    pseudo[0..4].copy_from_slice(&src_ip);
    pseudo[4..8].copy_from_slice(&dst_ip);
    pseudo[9] = proto;
    pseudo[10..12].copy_from_slice(&(l4_len as u16).to_be_bytes());
    if proto == crate::afriwall::PROTO_TCP {
        buf[l4 + 4..l4 + 8].copy_from_slice(&seq.to_be_bytes());
        buf[l4 + 8..l4 + 12].copy_from_slice(&ack.to_be_bytes());
        buf[l4 + 12] = 0x50;
        buf[l4 + 13] = tcp_flags;
        buf[l4 + 14..l4 + 16].copy_from_slice(&0x2400u16.to_be_bytes());
        buf[l4 + 20..l4 + 20 + payload.len()].copy_from_slice(payload);
        let mut sum = crate::afriwall::inet_sum_add(0, &pseudo);
        sum = crate::afriwall::inet_sum_add(sum, &buf[l4..l4 + l4_len]);
        let tck = crate::afriwall::inet_sum_fold(sum);
        buf[l4 + 16..l4 + 18].copy_from_slice(&tck.to_be_bytes());
    } else {
        buf[l4 + 4..l4 + 6].copy_from_slice(&(l4_len as u16).to_be_bytes());
        buf[l4 + 8..l4 + 8 + payload.len()].copy_from_slice(payload);
        let mut sum = crate::afriwall::inet_sum_add(0, &pseudo);
        sum = crate::afriwall::inet_sum_add(sum, &buf[l4..l4 + l4_len]);
        let mut uck = crate::afriwall::inet_sum_fold(sum);
        if uck == 0 {
            uck = 0xFFFF;
        }
        buf[l4 + 6..l4 + 8].copy_from_slice(&uck.to_be_bytes());
    }
    total
}

#[cfg(feature = "pc")]
fn afriwall_verify_cksums(fr: &[u8]) -> bool {
    let Ok(p) = crate::afriwall::parse_frame(fr) else {
        return false;
    };
    if p.ethertype != 0x0800 {
        return true;
    }
    if crate::afriwall::inet_checksum(&fr[p.ip_off..p.ip_off + p.ihl]) != 0 {
        return false;
    }
    let l4 = &fr[p.l4_off..p.ip_off + p.total_len];
    let mut pseudo = [0u8; 12];
    pseudo[0..4].copy_from_slice(&p.src_ip);
    pseudo[4..8].copy_from_slice(&p.dst_ip);
    pseudo[9] = p.proto;
    pseudo[10..12].copy_from_slice(&(l4.len() as u16).to_be_bytes());
    let mut sum = crate::afriwall::inet_sum_add(0, &pseudo);
    sum = crate::afriwall::inet_sum_add(sum, l4);
    crate::afriwall::inet_sum_fold(sum) == 0
}

/// Deterministic kernel-space self-test verifying SC-10a Conditions 2, 4, 5, 6:
/// fail-closed SipHash keying, 802.1Q/QinQ/tiny-frag, BCP 38, >4096 O(1) eviction,
/// SNAT/DNAT/Hairpin NAT (192.168.50.1), PassLocal, UDP 0xFFFF fold, ttl<=1, and CGNAT class 4.
#[cfg(feature = "pc")]
pub fn afriwall_selftest() -> bool {
    use crate::afriwall::*;

    // 1. SipHash RFC KAT + fail-closed RNG key lifecycle.
    let kat_k = [0u8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    let kat_m = [0u8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14];
    let k0 = u64::from_le_bytes([kat_k[0], kat_k[1], kat_k[2], kat_k[3], kat_k[4], kat_k[5], kat_k[6], kat_k[7]]);
    let k1 = u64::from_le_bytes([kat_k[8], kat_k[9], kat_k[10], kat_k[11], kat_k[12], kat_k[13], kat_k[14], kat_k[15]]);
    if siphash24(k0, k1, &kat_m) != 0xa129ca6149be45e5 {
        crate::kprintln!("[afriwall] selftest FAIL: siphash24 KAT");
        return false;
    }
    let mut sec = [0u8; 16];
    if crate::rng::fill_secret(&mut sec).is_err() {
        crate::drbg::wipe(&mut sec);
        crate::kprintln!("[afriwall] selftest FAIL: rng::fill_secret NoStrongSource");
        return false;
    }

    let wan = [203, 0, 113, 1];
    let lan_gw = [192, 168, 50, 1];
    let Some(fw_val) = AfriWall::try_new(wan, lan_gw, [192, 168, 50, 0], [255, 255, 255, 0]) else {
        crate::drbg::wipe(&mut sec);
        crate::kprintln!("[afriwall] selftest FAIL: OOM");
        return false;
    };
    let mut fw = alloc::boxed::Box::new(fw_val);
    if fw.syn_keys.emit([198, 51, 100, 9], wan, 1234, 80, 0x11223344, 100).is_some() {
        crate::drbg::wipe(&mut sec);
        crate::kprintln!("[afriwall] selftest FAIL: unkeyed SYN cookie emitted");
        return false;
    }
    fw.syn_keys.rotate(&sec, 100);
    crate::drbg::wipe(&mut sec);
    fw.set_local_service(PROTO_TCP, 80, true);
    fw.set_local_service(PROTO_UDP, 53, true);
    if !fw.add_dnat(PROTO_TCP, 8443, [192, 168, 50, 2], 443) {
        crate::kprintln!("[afriwall] selftest FAIL: add_dnat");
        return false;
    }

    let mut f = [0u8; 160];

    // 2. 802.1Q, nested QinQ drop, tiny frag drop, ttl <= 1 drop.
    let n_vlan = afriwall_build_test_frame(&mut f, Some(10), 64, PROTO_TCP, [192, 168, 50, 2], [93, 184, 216, 34], 41000, 80, TCP_SYN, 1, 0, b"");
    if parse_frame(&f[..n_vlan]).ok().and_then(|p| p.vlan) != Some(10) {
        crate::kprintln!("[afriwall] selftest FAIL: 802.1Q parse");
        return false;
    }
    // Nested QinQ inside 802.1Q
    f[16..18].copy_from_slice(&0x8100u16.to_be_bytes());
    if fw.eval_packet(Zone::Wan, &f[..n_vlan], 1000, 100) != AfriWallVerdict::Drop(DropReason::MalformedPacket) {
        crate::kprintln!("[afriwall] selftest FAIL: QinQ not dropped");
        return false;
    }
    // Tiny fragment (frag_off == 1 -> 8 bytes)
    let n_tiny = afriwall_build_test_frame(&mut f, None, 64, PROTO_TCP, [198, 51, 100, 9], wan, 50000, 80, TCP_SYN, 1, 0, b"");
    f[14 + 6] = 0x20;
    f[14 + 7] = 0x01;
    f[14 + 10..14 + 12].copy_from_slice(&[0, 0]);
    let ipck = inet_checksum(&f[14..34]);
    f[14 + 10..14 + 12].copy_from_slice(&ipck.to_be_bytes());
    if fw.eval_packet(Zone::Wan, &f[..n_tiny], 1000, 100) != AfriWallVerdict::Drop(DropReason::MalformedPacket) {
        crate::kprintln!("[afriwall] selftest FAIL: tiny frag not dropped");
        return false;
    }

    // 3. BCP 38 spoofing + DHCP bootstrap exception.
    let n_spoof = afriwall_build_test_frame(&mut f, None, 64, PROTO_TCP, [192, 168, 50, 9], wan, 4444, 80, TCP_SYN, 1, 0, b"");
    if fw.eval_packet(Zone::Wan, &f[..n_spoof], 1000, 100) != AfriWallVerdict::Drop(DropReason::Bcp38Spoof) {
        crate::kprintln!("[afriwall] selftest FAIL: BCP 38 LAN-on-WAN not dropped");
        return false;
    }
    let n_dhcp = afriwall_build_test_frame(&mut f, None, 64, PROTO_UDP, [0, 0, 0, 0], [255, 255, 255, 255], 67, 68, 0, 0, 0, b"dhcp");
    if fw.eval_packet(Zone::Wan, &f[..n_dhcp], 1000, 100) != AfriWallVerdict::PassLocal {
        crate::kprintln!("[afriwall] selftest FAIL: DHCP bootstrap denied");
        return false;
    }

    // 4. Local listener PassLocal vs Hairpin NAT vs SNAT vs DNAT vs ttl<=1 vs UDP 0xFFFF.
    let n_loc = afriwall_build_test_frame(&mut f, None, 64, PROTO_TCP, [192, 168, 50, 3], wan, 51000, 80, TCP_SYN, 1, 0, b"");
    if fw.eval_packet(Zone::Lan, &f[..n_loc], 1000, 100) != AfriWallVerdict::PassLocal {
        crate::kprintln!("[afriwall] selftest FAIL: LAN->WAN local listener did not return PassLocal");
        return false;
    }
    // Hairpin NAT: LAN 192.168.50.3 -> wan:8443 (DNAT to 192.168.50.2:443)
    let n_hp = afriwall_build_test_frame(&mut f, None, 64, PROTO_TCP, [192, 168, 50, 3], wan, 51001, 8443, TCP_SYN, 10, 0, b"hi");
    let AfriWallVerdict::NatRewrite(hp_rw) = fw.eval_packet(Zone::Lan, &f[..n_hp], 1000, 100) else {
        crate::kprintln!("[afriwall] selftest FAIL: Hairpin NAT verdict missing");
        return false;
    };
    if !hp_rw.is_hairpin || hp_rw.new_src.0 != lan_gw || hp_rw.new_dst != ([192, 168, 50, 2], 443) {
        crate::kprintln!("[afriwall] selftest FAIL: Hairpin NAT endpoints mismatch");
        return false;
    }
    let hp_p = parse_frame(&f[..n_hp]).unwrap();
    if apply_nat_rewrite(&mut f[..n_hp], &hp_p, &hp_rw).is_err() || !afriwall_verify_cksums(&f[..n_hp]) {
        crate::kprintln!("[afriwall] selftest FAIL: Hairpin rewrite checksum");
        return false;
    }
    // Hairpin reply: 192.168.50.2:443 -> 192.168.50.1:hp_rw.new_src.1
    let n_hprep = afriwall_build_test_frame(&mut f, None, 64, PROTO_TCP, [192, 168, 50, 2], lan_gw, 443, hp_rw.new_src.1, TCP_SYN | TCP_ACK, 20, 11, b"ok");
    let AfriWallVerdict::NatRewrite(hpr_rw) = fw.eval_packet(Zone::Lan, &f[..n_hprep], 1010, 100) else {
        crate::kprintln!("[afriwall] selftest FAIL: Hairpin reply verdict missing");
        return false;
    };
    if hpr_rw.new_src != (wan, 8443) || hpr_rw.new_dst != ([192, 168, 50, 3], 51001) {
        crate::kprintln!("[afriwall] selftest FAIL: Hairpin reply un-NAT mismatch");
        return false;
    }

    // SNAT: LAN 192.168.50.2:41000 -> 93.184.216.34:80
    let n_sn = afriwall_build_test_frame(&mut f, None, 64, PROTO_TCP, [192, 168, 50, 2], [93, 184, 216, 34], 41000, 80, TCP_SYN, 100, 0, b"");
    let AfriWallVerdict::NatRewrite(sn_rw) = fw.eval_packet(Zone::Lan, &f[..n_sn], 1020, 100) else {
        crate::kprintln!("[afriwall] selftest FAIL: SNAT verdict missing");
        return false;
    };
    if !sn_rw.is_snat || sn_rw.new_src.0 != wan {
        crate::kprintln!("[afriwall] selftest FAIL: SNAT src mismatch");
        return false;
    }
    // TTL <= 1 drop before decrement
    let n_ttl = afriwall_build_test_frame(&mut f, None, 1, PROTO_TCP, [192, 168, 50, 2], [93, 184, 216, 34], 41001, 80, TCP_SYN, 100, 0, b"");
    let ttl_before = f[14 + 8];
    if fw.eval_packet(Zone::Lan, &f[..n_ttl], 1020, 100) != AfriWallVerdict::Drop(DropReason::TtlExpired)
        || f[14 + 8] != ttl_before
    {
        crate::kprintln!("[afriwall] selftest FAIL: ttl<=1 not dropped before decrement");
        return false;
    }

    // UDP 0x0000 -> 0xFFFF fold on NAT rewrite (2-step 1s-complement exact probe).
    let rw_zero = NatRewrite {
        out_if: 0,
        vlan: 0,
        new_src: (wan, 45001),
        new_dst: ([93, 184, 216, 34], 5353),
        is_snat: true,
        is_dnat: false,
        is_hairpin: false,
    };
    let n_u0 = afriwall_build_test_frame(&mut f, None, 64, PROTO_UDP, [192, 168, 50, 2], [93, 184, 216, 34], 45000, 5353, 0, 0, 0, &[0, 0, 0, 0]);
    let up0 = parse_frame(&f[..n_u0]).unwrap();
    let mut fc0 = [0u8; 160];
    fc0[..n_u0].copy_from_slice(&f[..n_u0]);
    let _ = apply_nat_rewrite(&mut fc0[..n_u0], &up0, &rw_zero);
    let uck0 = u16::from_be_bytes([fc0[up0.l4_off + 6], fc0[up0.l4_off + 7]]);
    let cancel = if uck0 == 0xFFFF { 0u16 } else { uck0 };
    let target_pay = [(cancel >> 8) as u8, cancel as u8, 0, 0];
    let n_u = afriwall_build_test_frame(&mut f, None, 64, PROTO_UDP, [192, 168, 50, 2], [93, 184, 216, 34], 45000, 5353, 0, 0, 0, &target_pay);
    let up = parse_frame(&f[..n_u]).unwrap();
    let mut fc = [0u8; 160];
    fc[..n_u].copy_from_slice(&f[..n_u]);
    if apply_nat_rewrite(&mut fc[..n_u], &up, &rw_zero).is_err()
        || u16::from_be_bytes([fc[up.l4_off + 6], fc[up.l4_off + 7]]) != 0xFFFF
        || !afriwall_verify_cksums(&fc[..n_u])
    {
        crate::kprintln!("[afriwall] selftest FAIL: UDP 0x0000 -> 0xFFFF fold verification");
        return false;
    }

    // 5. Flood > 4096 entries across 4500 distinct public /24s asserting bounded O(1) probe steps <= 8 and eviction.
    for i in 0u32..4500 {
        let s = [(11 + (i / 250)) as u8, (i % 250) as u8, 1, 1];
        let n_fl = afriwall_build_test_frame(&mut f, None, 64, PROTO_TCP, s, wan, 1024 + (i % 60000) as u16, 80, TCP_SYN, i, 0, b"");
        let _ = fw.eval_packet(Zone::Wan, &f[..n_fl], 2000 + i as u64, 100);
        if fw.conntrack.last_probe_steps as usize > CONNTRACK_PROBE_MAX || fw.conntrack.active_count > MAX_CONNTRACK {
            crate::kprintln!("[afriwall] selftest FAIL: conntrack O(1) or MAX_CONNTRACK bound exceeded");
            return false;
        }
    }
    if fw.conntrack.evicted_total == 0 {
        crate::kprintln!("[afriwall] selftest FAIL: expected >4096 flood eviction");
        return false;
    }

    // 6. ip_class bit 4 CGNAT + EgressPolicy matrix.
    if ip_class([100, 64, 0, 1]) != Some(4)
        || ip_class([100, 127, 255, 254]) != Some(4)
        || CLASS_NAMES[4] != "carrier nat"
    {
        crate::kprintln!("[afriwall] selftest FAIL: ip_class CGNAT bit 4");
        return false;
    }
    if EgressPolicy::LanOnly.allows([100, 64, 1, 1], 80, PROTO_TCP)
        || !EgressPolicy::FullWan.allows([100, 64, 1, 1], 80, PROTO_TCP)
    {
        crate::kprintln!("[afriwall] selftest FAIL: EgressPolicy CGNAT gate");
        return false;
    }

    crate::kprintln!(
        "[afriwall] selftest: PASS (kat=ok bcp38=ok hairpin=192.168.50.1 flood_evict={} max_probes<={} cgnat_bit4=ok)",
        fw.conntrack.evicted_total,
        CONNTRACK_PROBE_MAX
    );
    true
}

// ---------------------------------------------------------------------------
// SC-10b-net: Single-Pass `NET_RX_USED` RX Demuxer, `S3` Unified Multi-Socket
// Table (`MAX_SOCKETS = 256`, lazily allocated), Multi-NIC L3 NAT/Forwarding,
// and `#![forbid(unsafe_code)]` RFC 8290 `afri-sqm` Egress Scheduler.
// ---------------------------------------------------------------------------

#[cfg(feature = "pc")]
pub(crate) fn emu_active() -> bool {
    pci::emu_active()
}

#[cfg(feature = "pc")]
pub(crate) fn pc_eth0_tx_raw(frame: &[u8]) -> bool {
    if !net_present() || frame.is_empty() || frame.len() > 1514 {
        return false;
    }
    // SAFETY: single-core kernel context.
    unsafe {
        tx_settle();
        tx_raw(frame);
    }
    true
}

#[cfg(feature = "pc")]
pub(crate) fn aux_send(unit: usize, frame: &[u8]) -> bool {
    pci::aux_send(unit, frame)
}

#[cfg(feature = "pc")]
pub(crate) fn aux_rx_ready(unit: usize) -> bool {
    pci::aux_rx_ready(unit)
}

#[cfg(feature = "pc")]
pub(crate) fn aux_recv(unit: usize, dst: &mut [u8]) -> Option<usize> {
    pci::aux_recv(unit, dst)
}

#[cfg(feature = "pc")]
static mut AFRI_SQM: crate::afri_sqm::AfriSqm = crate::afri_sqm::AfriSqm::disabled();
#[cfg(feature = "pc")]
static FORWARD_ACTIVE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

#[cfg(feature = "pc")]
pub fn afrisqm_enable(flows: usize, pool_cap: usize) -> bool {
    let mut sec = [0u8; 16];
    let cyc = crate::timer::cycles().to_le_bytes();
    if crate::rng::fill_secret(&mut sec).is_err() {
        for i in 0..4 {
            let r = crate::rng::next_u32().to_le_bytes();
            sec[i * 4..i * 4 + 4].copy_from_slice(&r);
        }
        for i in 0..8 {
            sec[i] ^= cyc[i];
        }
    }
    let k0 = u64::from_le_bytes([sec[0], sec[1], sec[2], sec[3], sec[4], sec[5], sec[6], sec[7]]);
    let k1 = u64::from_le_bytes([sec[8], sec[9], sec[10], sec[11], sec[12], sec[13], sec[14], sec[15]]);
    crate::drbg::wipe(&mut sec);

    let mut cfg = crate::afri_sqm::SqmConfig::new([k0, k1]);
    cfg.num_flows = flows;
    cfg.pool_cap = pool_cap;
    // SAFETY: single-core kernel context.
    let ok = unsafe { (*addr_of_mut!(AFRI_SQM)).enable(cfg) };
    crate::kprintln!(
        "[afrisqm] enable (flows={}, cap={}): {}",
        flows,
        pool_cap,
        if ok { "ok" } else { "FAILED" }
    );
    ok
}

#[cfg(feature = "pc")]
pub fn afrisqm_disable() {
    // SAFETY: single-core kernel context.
    unsafe { (*addr_of_mut!(AFRI_SQM)).disable() };
    crate::kprintln!("[afrisqm] disabled (pool freed)");
}

#[cfg(feature = "pc")]
pub fn afrisqm_status() {
    // SAFETY: single-core kernel context.
    let st = unsafe { (*addr_of!(AFRI_SQM)).stats() };
    if !st.enabled {
        crate::kprintln!("[afrisqm] status: disabled (0 B allocated)");
        return;
    }
    crate::kprintln!(
        "[afrisqm] status: enabled flows={} in_use={}/{} queued={}B enq={} deq={} sparse={} old={} codel_drop={} backlog_drop={} max_sojourn_us={}",
        st.num_flows,
        st.in_use,
        st.pool_cap,
        st.queued_bytes,
        st.enqueued,
        st.dequeued,
        st.sparse_dequeues,
        st.old_dequeues,
        st.codel_drops,
        st.backlog_drops,
        st.max_sojourn_ns / 1000
    );
}

#[cfg(feature = "pc")]
unsafe fn tx_raw_on_hw(if_idx: usize, frame: &[u8]) {
    if if_idx == 0 && net_present() {
        tx_settle();
        tx_raw(frame);
        crate::nic::bump_tx(0);
    } else {
        let _ = crate::nic::send_on(if_idx, frame);
    }
}

#[cfg(feature = "pc")]
unsafe fn tx_frame_raw_on(if_idx: usize, frame: &[u8]) {
    if (*addr_of!(AFRILINK)).is_some() {
        if let Some(pbuf) = (*addr_of_mut!(AFRILINK_TX_BUF)).as_deref_mut() {
            if let Some(plen) = afrilink_pppoe_wrap(if_idx, frame, &mut pbuf[..]) {
                tx_raw_on_hw(if_idx, &pbuf[..plen]);
                return;
            }
        }
    }
    tx_raw_on_hw(if_idx, frame);
}

#[cfg(feature = "pc")]
static mut SQM_FLUSH_BUF: [u8; crate::afri_sqm::MAX_PKT_BYTES] = [0u8; crate::afri_sqm::MAX_PKT_BYTES];

#[cfg(feature = "pc")]
#[inline(never)]
pub fn afrisqm_tx_flush() {
    // SAFETY: single-core kernel context.
    unsafe {
        let sqm = &mut *addr_of_mut!(AFRI_SQM);
        if !sqm.is_enabled() {
            return;
        }
        let now_ns = crate::timer::monotonic_ns();
        let pkt = &mut *addr_of_mut!(SQM_FLUSH_BUF);
        let mut budget = 64usize;
        while budget > 0 {
            let Some(meta) = sqm.dequeue_into(now_ns, pkt) else {
                break;
            };
            if meta.copied_len > 0 {
                tx_frame_raw_on(meta.if_idx as usize, &pkt[..meta.copied_len]);
            }
            budget -= 1;
        }
    }
}

#[cfg(feature = "pc")]
unsafe fn tx_via_sqm_or_raw(if_idx: usize, frame: &[u8]) {
    let sqm = &mut *addr_of_mut!(AFRI_SQM);
    if sqm.is_enabled() {
        let now_ns = crate::timer::monotonic_ns();
        let _ = sqm.enqueue(frame, if_idx as u8, 0, now_ns);
        afrisqm_tx_flush();
    } else {
        tx_frame_raw_on(if_idx, frame);
    }
}

#[cfg(feature = "pc")]
pub fn afrisqm_saturation_test() -> bool {
    let ok = crate::afri_sqm::selftest_verify();
    // Run live test on a fresh isolated instance with explicit latency/priority assertions.
    let cfg = crate::afri_sqm::SqmConfig::new([0xA1B2_C3D4_E5F6_0718, 0x9081_7263_5445_3627]);
    let mut sqm = crate::afri_sqm::AfriSqm::disabled();
    if !ok || !sqm.enable(cfg) {
        crate::kprintln!("[afrisqm] sattest: FAIL (init)");
        return false;
    }

    let mut bulk = [0u8; 1400];
    bulk[12..14].copy_from_slice(&0x0800u16.to_be_bytes());
    bulk[14] = 0x45;
    bulk[22] = 64;
    bulk[23] = 6;
    bulk[26..30].copy_from_slice(&[192, 168, 50, 10]);
    bulk[30..34].copy_from_slice(&[198, 51, 100, 2]);
    bulk[34..36].copy_from_slice(&50000u16.to_be_bytes());
    bulk[36..38].copy_from_slice(&8080u16.to_be_bytes());

    let mut dns = [0u8; 64];
    dns[12..14].copy_from_slice(&0x0800u16.to_be_bytes());
    dns[14] = 0x45;
    dns[22] = 64;
    dns[23] = 17;
    dns[26..30].copy_from_slice(&[192, 168, 50, 10]);
    dns[30..34].copy_from_slice(&[198, 51, 100, 53]);
    dns[34..36].copy_from_slice(&50002u16.to_be_bytes());
    dns[36..38].copy_from_slice(&53u16.to_be_bytes());

    let (b_flow, _) = crate::afri_sqm::extract_flow_hash(cfg.hash_seed, &bulk, cfg.num_flows);
    let (d_flow, _) = crate::afri_sqm::extract_flow_hash(cfg.hash_seed, &dns, cfg.num_flows);
    let t0 = crate::timer::monotonic_ns();
    for i in 0..600u64 {
        let _ = sqm.enqueue(&bulk, 0, 0, t0 + i * 1_000);
        if i == 3 {
            let _ = sqm.dequeue(t0 + 4_000);
            let _ = sqm.dequeue(t0 + 5_000);
        }
    }
    let eq = sqm.enqueue(&dns, 0, 0, t0 + 120_000_000);
    let first = sqm.dequeue(t0 + 121_000_000);
    let mut scratch = [0u8; crate::afri_sqm::MAX_PKT_BYTES];
    let _ = sqm.dequeue_into(t0 + 122_000_000, &mut scratch);
    let _ = sqm.drain_all(t0 + 260_000_000);
    let st = sqm.stats();
    let (fp, fb, ld) = sqm.debug_accounting();
    let sparse_first = first.as_ref().is_some_and(|p| p.flow_idx == d_flow && p.from_new_list);
    let fat_dropped = matches!(eq, crate::afri_sqm::EnqueueStatus::QueuedAfterFatDrop { dropped_flow, .. } if dropped_flow == b_flow);
    let pass = sparse_first && fat_dropped && st.codel_drops > 0 && st.backlog_drops > 0 && st.in_use == 0 && fp == 0 && fb == 0 && ld == 0;
    sqm.disable();
    crate::kprintln!(
        "[afrisqm] sattest: {} (sparse_first={} fat_dropped={} backlog_drops={} codel_drops={} leaks=0)",
        if pass { "PASS" } else { "FAIL" },
        sparse_first,
        fat_dropped,
        st.backlog_drops,
        st.codel_drops
    );
    pass
}

// ---------------------------------------------------------------------------
// S3 Unified Multi-Socket Engine (`MAX_SOCKETS = 256`, lazily allocated) &
// Single-Pass `NET_RX_USED` RX Demuxer.
// ---------------------------------------------------------------------------

#[cfg(feature = "pc")]
pub const S3_MAX_SOCKETS: usize = 256;

#[cfg(feature = "pc")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum S3TcpState {
    Free,
    SynSent,
    Established,
    Closed,
}

#[cfg(feature = "pc")]
struct S3Conn {
    id: u32,
    state: S3TcpState,
    our_ip: [u8; 4],
    ip: [u8; 4],
    mac: [u8; 6],
    sport: u16,
    dport: u16,
    seq: u32,
    ack: u32,
    acked: u32,
    peer_fin: bool,
    peer_rst: bool,
    too_big: bool,
    unbounded_in: bool,
    loopback_srv_id: u32,
    adv_win: usize,
    total: u64,
    stash: alloc::vec::Vec<u8>,
    stash_at: usize,
    stash_len: usize,
    ooo: [(u32, u32); CONN_HOLES],
    nooo: usize,
    dial_rto_at: u64,
    dial_rto_ms: u64,
    dial_retx: u32,
    proxy_kind: u8,
    proxy_step: u8,
    proxy_dst_ip: [u8; 4],
    proxy_dst_port: u16,
}

#[cfg(feature = "pc")]
impl S3Conn {
    fn empty() -> Self {
        Self {
            id: 0,
            state: S3TcpState::Free,
            our_ip: [0; 4],
            ip: [0; 4],
            mac: [0; 6],
            sport: 0,
            dport: 0,
            seq: 0,
            ack: 0,
            acked: 0,
            peer_fin: false,
            peer_rst: false,
            too_big: false,
            unbounded_in: false,
            loopback_srv_id: 0,
            adv_win: CONN_BUF,
            total: 0,
            stash: alloc::vec::Vec::new(),
            stash_at: 0,
            stash_len: 0,
            ooo: [(0, 0); CONN_HOLES],
            nooo: 0,
            dial_rto_at: 0,
            dial_rto_ms: TCP_RTO_MS,
            dial_retx: 0,
            proxy_kind: 0,
            proxy_step: 0,
            proxy_dst_ip: [0; 4],
            proxy_dst_port: 0,
        }
    }

    fn release(&mut self) {
        self.id = 0;
        self.state = S3TcpState::Free;
        self.stash = alloc::vec::Vec::new();
        self.stash_at = 0;
        self.stash_len = 0;
        self.nooo = 0;
        self.peer_fin = false;
        self.peer_rst = false;
        self.too_big = false;
        self.unbounded_in = false;
        self.loopback_srv_id = 0;
        self.total = 0;
        self.proxy_kind = 0;
        self.proxy_step = 0;
        self.proxy_dst_ip = [0; 4];
        self.proxy_dst_port = 0;
    }
}

#[cfg(feature = "pc")]
struct S3DnsPending {
    active: bool,
    is_mx: bool,
    server: [u8; 4],
    port: u16,
    id: u16,
    q: [u8; 260],
    qlen: usize,
    answer: Option<Option<[u8; 4]>>,
    mx_done: bool,
    mx_ok: bool,
    mx_host: [u8; 253],
    mx_len: usize,
    dropped: u32,
}

#[cfg(feature = "pc")]
impl S3DnsPending {
    const fn empty() -> Self {
        Self {
            active: false,
            is_mx: false,
            server: [0; 4],
            port: 0,
            id: 0,
            q: [0; 260],
            qlen: 0,
            answer: None,
            mx_done: false,
            mx_ok: false,
            mx_host: [0; 253],
            mx_len: 0,
            dropped: 0,
        }
    }
}

#[cfg(feature = "pc")]
struct S3Engine {
    conns: alloc::vec::Vec<S3Conn>,
    next_id: u32,
    legacy_id: u32,
}

#[cfg(feature = "pc")]
impl S3Engine {
    fn new() -> Self {
        Self {
            conns: alloc::vec::Vec::new(),
            next_id: 1,
            legacy_id: 0,
        }
    }

    fn open_count(&self) -> usize {
        self.conns.iter().filter(|c| c.state != S3TcpState::Free).count()
    }

    fn find_mut(&mut self, id: u32) -> Option<&mut S3Conn> {
        if id == 0 {
            return None;
        }
        self.conns.iter_mut().find(|c| c.state != S3TcpState::Free && c.id == id)
    }
}

#[cfg(feature = "pc")]
static mut S3_ENG: Option<alloc::boxed::Box<S3Engine>> = None;
#[cfg(feature = "pc")]
static mut S3_DNS: S3DnsPending = S3DnsPending::empty();
#[cfg(feature = "pc")]
static mut RX_DEMUX_CUR: u16 = 0;
#[cfg(feature = "pc")]
static mut RX_DEMUX_ARMED: bool = false;
#[cfg(feature = "pc")]
static mut RX_DEMUX_PASSES: u64 = 0;
#[cfg(feature = "pc")]
static mut LAN_ARP_CACHE: [([u8; 4], [u8; 6], u8, u16); 16] = [([0; 4], [0; 6], 0, 0); 16];
#[cfg(feature = "pc")]
static mut LAN_ARP_NEXT: usize = 0;

#[cfg(feature = "pc")]
#[inline]
fn norm_lan_vlan(vlan_id: u16) -> u16 {
    if vlan_id <= 1 { 0 } else { vlan_id }
}

#[cfg(feature = "pc")]
fn lan_arp_valid_for_vlan(ip: [u8; 4], vlan_id: u16) -> bool {
    match vlan_id {
        20 => ip[0] == 192 && ip[1] == 168 && ip[2] == 60 && (2..=254).contains(&ip[3]),
        30 => ip[0] == 192 && ip[1] == 168 && ip[2] == 70 && (2..=254).contains(&ip[3]),
        0 | 1 | 10 => {
            if ip[0] == 0 || ip[0] == 127 || ip[0] >= 224 {
                return false;
            }
            if ip[0] == 192 && ip[1] == 168 && (ip[2] == 60 || ip[2] == 70) {
                return false;
            }
            if ip == [192, 168, 50, 0] || ip == [192, 168, 50, 1] || ip == [192, 168, 50, 255] {
                return false;
            }
            true
        }
        _ => false,
    }
}

#[cfg(feature = "pc")]
unsafe fn lan_arp_put(ip: [u8; 4], mac: [u8; 6], if_idx: u8) {
    lan_arp_put_vlan(ip, mac, if_idx, 0);
}

#[cfg(feature = "pc")]
unsafe fn lan_arp_put_vlan(ip: [u8; 4], mac: [u8; 6], if_idx: u8, vlan_id: u16) {
    if ip == [0; 4] || (mac[0] & 1) != 0 || !lan_arp_valid_for_vlan(ip, vlan_id) {
        return;
    }
    let nv = norm_lan_vlan(vlan_id);
    for e in &mut *addr_of_mut!(LAN_ARP_CACHE) {
        if e.0 == ip && norm_lan_vlan(e.3) == nv {
            e.1 = mac;
            e.2 = if_idx;
            e.3 = nv;
            return;
        }
    }
    let idx = LAN_ARP_NEXT % 16;
    (*addr_of_mut!(LAN_ARP_CACHE))[idx] = (ip, mac, if_idx, nv);
    LAN_ARP_NEXT = idx + 1;
}

#[cfg(feature = "pc")]
unsafe fn lan_arp_get_vlan(ip: &[u8; 4], vlan_id: u16) -> Option<([u8; 6], u8)> {
    lan_arp_get_full_vlan(ip, vlan_id).map(|(m, i, _)| (m, i))
}

#[cfg(feature = "pc")]
unsafe fn lan_arp_get_full_vlan(ip: &[u8; 4], vlan_id: u16) -> Option<([u8; 6], u8, u16)> {
    let nv = norm_lan_vlan(vlan_id);
    (*addr_of!(LAN_ARP_CACHE))
        .iter()
        .find(|e| e.0 == *ip && e.1 != [0; 6] && norm_lan_vlan(e.3) == nv)
        .map(|e| (e.1, e.2, e.3))
}

#[cfg(feature = "pc")]
unsafe fn lan_arp_get(ip: &[u8; 4]) -> Option<([u8; 6], u8)> {
    lan_arp_get_vlan(ip, 0)
}

#[cfg(feature = "pc")]
unsafe fn s3_eng_or_init() -> Option<&'static mut S3Engine> {
    if (*addr_of!(S3_ENG)).is_none() {
        *addr_of_mut!(S3_ENG) = Some(alloc::boxed::Box::new(S3Engine::new()));
    }
    (*addr_of_mut!(S3_ENG)).as_deref_mut()
}

#[cfg(feature = "pc")]
unsafe fn s3_shrink_if_idle() {
    let keep = (*addr_of!(S3_ENG)).as_ref().is_some_and(|e| e.open_count() > 0 || e.legacy_id != 0);
    if !keep {
        *addr_of_mut!(S3_ENG) = None;
    }
    rx_demux_sync_active();
}

#[cfg(feature = "pc")]
pub fn s3_open_count() -> usize {
    // SAFETY: single-core kernel context.
    unsafe { (*addr_of!(S3_ENG)).as_ref().map_or(0, |e| e.open_count()) }
}

#[cfg(feature = "pc")]
pub fn s3_is_open(id: u32) -> bool {
    if id == 0 {
        return false;
    }
    // SAFETY: single-core kernel context.
    unsafe {
        (*addr_of!(S3_ENG))
            .as_ref()
            .is_some_and(|e| e.conns.iter().any(|c| c.state != S3TcpState::Free && c.id == id))
    }
}

#[cfg(feature = "pc")]
static S3_ARP_WAIT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

#[cfg(feature = "pc")]
unsafe fn s3_rx_demux_active() -> bool {
    RX_DEMUX_ARMED
        || (*addr_of!(SRV_ENG)).rx_active
        || s3_open_count() > 0
        || FORWARD_ACTIVE.load(core::sync::atomic::Ordering::Acquire)
        || (*addr_of!(S3_DNS)).active
        || S3_ARP_WAIT.load(core::sync::atomic::Ordering::Acquire)
        || afrilink_enabled()
        || afrispot_enabled()
}

#[cfg(feature = "pc")]
unsafe fn rx_demux_sync_active() {
    let want = (*addr_of!(SRV_ENG)).rx_active
        || s3_open_count() > 0
        || FORWARD_ACTIVE.load(core::sync::atomic::Ordering::Acquire)
        || (*addr_of!(S3_DNS)).active
        || S3_ARP_WAIT.load(core::sync::atomic::Ordering::Acquire)
        || *addr_of!(VPN_HS_WAIT)
        || afrilink_enabled()
        || afrispot_enabled();
    if want && !RX_DEMUX_ARMED {
        if net_present() {
            rx_reclaim();
            RX_DEMUX_CUR = used_idx(addr_of!(NET_RX_USED.idx));
        }
        RX_DEMUX_ARMED = true;
    } else if !want {
        RX_DEMUX_ARMED = false;
    }
}

#[cfg(feature = "pc")]
unsafe fn arp_answer_on(if_idx: usize, our_ip: &[u8; 4], fr: &[u8]) {
    arp_answer_on_vlan(if_idx, 0, our_ip, fr);
}

#[cfg(feature = "pc")]
unsafe fn arp_answer_on_vlan(if_idx: usize, vlan_id: u16, our_ip: &[u8; 4], fr: &[u8]) {
    if *our_ip == [0; 4] {
        return;
    }
    let Some(a) = crate::netparse::arp(fr) else { return };
    if a.op != 1 || a.tpa != *our_ip {
        return;
    }
    let our_mac = {
        let m = crate::nic::mac_of(if_idx);
        if m != [0; 6] {
            m
        } else if vlan_id <= 1 {
            afrispot_ap_bssid().unwrap_or([0; 6])
        } else {
            [0; 6]
        }
    };
    if our_mac == [0; 6] {
        return;
    }
    let mut f = [0u8; 46];
    f[0..6].copy_from_slice(&a.sha);
    f[6..12].copy_from_slice(&our_mac);
    f[12] = 0x08;
    f[13] = 0x06;
    f[14] = 0;
    f[15] = 1;
    f[16] = 0x08;
    f[17] = 0;
    f[18] = 6;
    f[19] = 4;
    f[20] = 0;
    f[21] = 2;
    f[22..28].copy_from_slice(&our_mac);
    f[28..32].copy_from_slice(our_ip);
    f[32..38].copy_from_slice(&a.sha);
    f[38..42].copy_from_slice(&a.spa);
    let tx_len = eth_insert_vlan(&mut f, 42, vlan_id);
    if vlan_id <= 1 && afrispot_ap_tx_if_match(&a.sha, &f[..tx_len]) {
        return;
    }
    if crate::nic::slot(if_idx).is_some() {
        tx_via_sqm_or_raw(if_idx, &f[..tx_len]);
    }
}

#[cfg(feature = "pc")]
unsafe fn resolve_forward_dst_mac(out_if: usize, dst_ip: [u8; 4], our_wan_ip: [u8; 4], vlan_id: u16) -> Option<[u8; 6]> {
    if let Some(m) = afrilink_resolve_mac(out_if, dst_ip) {
        return Some(m);
    }
    if out_if == 0 {
        let mask = read_volatile(addr_of!(DHCP_MASK));
        let gw = read_volatile(addr_of!(DHCP_GW));
        let on_link = mask != [0; 4] && (0..4).all(|i| dst_ip[i] & mask[i] == our_wan_ip[i] & mask[i]);
        let hop = if on_link || gw == [0; 4] { dst_ip } else { gw };
        if let Some(m) = arp_cache_get(&hop) {
            return Some(m);
        }
        if let Some((m, _)) = lan_arp_get_vlan(&hop, vlan_id) {
            return Some(m);
        }
        if GW_KNOWN {
            return Some(read_volatile(addr_of!(GW_MAC)));
        }
        if DHCP_SERVER_MAC != [0; 6] {
            return Some(DHCP_SERVER_MAC);
        }
        None
    } else {
        if let Some((m, _)) = lan_arp_get_vlan(&dst_ip, vlan_id) {
            return Some(m);
        }
        arp_cache_get(&dst_ip)
    }
}

#[cfg(feature = "pc")]
unsafe fn forward_ttl_decrement(fr: &mut [u8], ip_off: usize, ihl: usize) -> bool {
    if fr.len() < ip_off + ihl || ihl < 20 {
        return false;
    }
    let ttl = fr[ip_off + 8];
    if ttl <= 1 {
        return false;
    }
    fr[ip_off + 8] = ttl - 1;
    fr[ip_off + 10] = 0;
    fr[ip_off + 11] = 0;
    let csum = crate::afriwall::inet_checksum(&fr[ip_off..ip_off + ihl]);
    let cb = csum.to_be_bytes();
    fr[ip_off + 10] = cb[0];
    fr[ip_off + 11] = cb[1];
    true
}

#[cfg(feature = "pc")]
static mut VPN_HS_WAIT: bool = false;
#[cfg(feature = "pc")]
static mut VPN_HS_RESP: Option<alloc::vec::Vec<u8>> = None;

#[cfg(feature = "pc")]
unsafe fn vpn_tx_outer_udp(
    out_if: usize,
    src_mac: &[u8; 6],
    our_ip: [u8; 4],
    dst_mac: &[u8; 6],
    dst_ip: [u8; 4],
    sport: u16,
    dport: u16,
    payload: &[u8],
) -> bool {
    let udp_len = 8usize.saturating_add(payload.len());
    let ip_total = 20usize.saturating_add(udp_len);
    let frame_len = 14usize.saturating_add(ip_total);
    if frame_len > 1580 || our_ip == [0; 4] || dst_ip == [0; 4] {
        return false;
    }
    let mut fr = [0u8; 1600];
    fr[0..6].copy_from_slice(dst_mac);
    fr[6..12].copy_from_slice(src_mac);
    fr[12] = 0x08;
    fr[13] = 0x00;

    let tp = crate::afrivpn::tcp_params();
    let ipid = crate::afrivpn::next_ipid_be();
    let mut ip = [0u8; 20];
    ip[0] = 0x45;
    ip[2] = (ip_total >> 8) as u8;
    ip[3] = ip_total as u8;
    ip[4] = ipid[0];
    ip[5] = ipid[1];
    if tp.df {
        ip[6] = 0x40;
    }
    ip[8] = tp.ttl;
    ip[9] = 17; // UDP
    ip[12..16].copy_from_slice(&our_ip);
    ip[16..20].copy_from_slice(&dst_ip);
    let ipck = inet_checksum(&ip);
    ip[10] = (ipck >> 8) as u8;
    ip[11] = ipck as u8;
    fr[14..34].copy_from_slice(&ip);

    let mut udp = [0u8; 8];
    udp[0..2].copy_from_slice(&sport.to_be_bytes());
    udp[2..4].copy_from_slice(&dport.to_be_bytes());
    udp[4..6].copy_from_slice(&(udp_len as u16).to_be_bytes());
    let mut pseudo = [0u8; 12];
    pseudo[0..4].copy_from_slice(&our_ip);
    pseudo[4..8].copy_from_slice(&dst_ip);
    pseudo[9] = 17;
    pseudo[10..12].copy_from_slice(&(udp_len as u16).to_be_bytes());
    let mut sum = inet_sum_add(0, &pseudo);
    sum = inet_sum_add(sum, &udp);
    sum = inet_sum_add(sum, payload);
    let mut uck = inet_sum_fold(sum);
    if uck == 0 {
        uck = 0xFFFF;
    }
    udp[6..8].copy_from_slice(&uck.to_be_bytes());
    fr[34..42].copy_from_slice(&udp);
    fr[42..42 + payload.len()].copy_from_slice(payload);
    tx_via_sqm_or_raw(out_if, &fr[..frame_len]);
    true
}

/// Exchange Noise_KK UDP handshake (`MSG_INIT` -> `MSG_RESP`) with `ep_ip:ep_port`.
#[cfg(feature = "pc")]
pub fn vpn_udp_handshake(
    ep_ip: [u8; 4],
    ep_port: u16,
    local_port: u16,
    init_pkt: &[u8],
) -> Option<alloc::vec::Vec<u8>> {
    // SAFETY: single-core PC kernel context.
    unsafe {
        let Ok((wan_ip, ep_mac)) = s3_resolve_peer(ep_ip, false) else {
            return None;
        };
        let ep_if = afrilink_out_if_for(ep_ip);
        let wan_mac = if_mac_of(ep_if);
        *addr_of_mut!(VPN_HS_RESP) = None;
        *addr_of_mut!(VPN_HS_WAIT) = true;
        rx_demux_sync_active();
        for _ in 0..3 {
            if !vpn_tx_outer_udp(ep_if, &wan_mac, wan_ip, &ep_mac, ep_ip, local_port, ep_port, init_pkt) {
                break;
            }
            let deadline = tcp_rto_deadline(700);
            loop {
                rx_demux_pump();
                if let Some(resp) = (*addr_of_mut!(VPN_HS_RESP)).take() {
                    *addr_of_mut!(VPN_HS_WAIT) = false;
                    rx_demux_sync_active();
                    return Some(resp);
                }
                if deadline == 0 || crate::timer::cycles() >= deadline || net_abort() {
                    break;
                }
                core::hint::spin_loop();
            }
            if net_abort() {
                break;
            }
        }
        *addr_of_mut!(VPN_HS_WAIT) = false;
        *addr_of_mut!(VPN_HS_RESP) = None;
        rx_demux_sync_active();
        None
    }
}

#[cfg(feature = "pc")]
unsafe fn s3_send_tcp_frame(
    our_ip: &[u8; 4],
    dst_mac: &[u8; 6],
    dst_ip: &[u8; 4],
    sport: u16,
    dport: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    win: usize,
    data: &[u8],
) {
    tx_settle();
    let out_if = lan_out_if_for(*dst_ip).map_or_else(|| afrilink_out_if_for(*dst_ip), |(i, _, _)| i);
    let smac = if_mac_of(out_if);
    let buf = &mut *addr_of_mut!(TX_PKT_SCRATCH);
    let _win = WindowGuard::set(win);
    let len = build_tcp_frame_seg(buf, dst_mac, &smac, dst_ip, sport, dport, seq, ack, flags, CONN_SEG, data);
    if len == 0 {
        return;
    }
    set_window(&mut buf[..len]);
    let len = if flags & 0x02 != 0 { add_mss(buf, len) } else { len };
    if *our_ip != [10, 0, 2, 15] {
        set_src_ip(&mut buf[..len], our_ip);
    }
    if crate::afrivpn::noise_should_encap(*dst_ip) {
        if let Some(enc_payload) = crate::afrivpn::encap_ip_packet(&buf[14..len]) {
            let (ep_ip, ep_port) = crate::afrivpn::endpoint();
            let lport = crate::afrivpn::local_udp_port();
            let ep_if = afrilink_out_if_for(ep_ip);
            let wan_ip = afrilink_route_cfg(ep_if).map_or(DHCP_IP, |t| t.0);
            let wan_mac = if_mac_of(ep_if);
            let _ = vpn_tx_outer_udp(ep_if, &wan_mac, wan_ip, dst_mac, ep_ip, lport, ep_port, &enc_payload);
        }
        return;
    }
    tx_via_sqm_or_raw(out_if, &buf[..len]);
}

#[cfg(feature = "pc")]
#[inline(never)]
unsafe fn s3_handle_tcp_rx(c: &mut S3Conn, fr: &[u8], s: &Seg) {
    RX_COUNT += 1;
    if s.flags & 0x04 != 0 {
        c.peer_rst = true;
        c.state = S3TcpState::Closed;
        return;
    }
    if c.state == S3TcpState::SynSent {
        if (s.flags & 0x12) == 0x12 && s.ack == c.seq {
            c.state = S3TcpState::Established;
            c.acked = s.ack;
            c.ack = s.seq.wrapping_add(1);
            s3_send_tcp_frame(&c.our_ip, &c.mac, &c.ip, c.sport, c.dport, c.seq, c.ack, 0x10, CONN_BUF, &[]);
        }
        return;
    }
    if c.state != S3TcpState::Established {
        return;
    }
    if s.flags & 0x10 != 0 && seq_ge(s.ack, c.acked) {
        c.acked = s.ack;
    }
    let mut ack_needed = false;
    if s.dlen > 0 {
        if c.stash.len() < CONN_BUF && c.stash.try_reserve(CONN_BUF - c.stash.len()).is_ok() {
            c.stash.resize(CONN_BUF, 0);
        }
        if c.stash.len() < CONN_BUF {
            return;
        }
        let off = s.seq.wrapping_sub(c.ack) as i32;
        let n = s.dlen;
        if off < 0 || off as usize + n > CONN_BUF - c.stash_len {
            c.adv_win = CONN_BUF.saturating_sub(c.stash_len);
            s3_send_tcp_frame(&c.our_ip, &c.mac, &c.ip, c.sport, c.dport, c.seq, c.ack, 0x10, c.adv_win, &[]);
            return;
        }
        let off = off as usize;
        if off > 0 && c.nooo == CONN_HOLES && !c.ooo[..c.nooo].iter().any(|r| r.0 == s.seq) {
            c.adv_win = CONN_BUF.saturating_sub(c.stash_len);
            s3_send_tcp_frame(&c.our_ip, &c.mac, &c.ip, c.sport, c.dport, c.seq, c.ack, 0x10, c.adv_win, &[]);
            return;
        }
        if c.stash_at + c.stash_len + off + n > CONN_BUF {
            c.stash.copy_within(c.stash_at..CONN_BUF, 0);
            c.stash_at = 0;
        }
        let at = c.stash_at + c.stash_len + off;
        c.stash[at..at + n].copy_from_slice(&fr[s.doff..s.doff + n]);
        if off > 0 {
            if !c.ooo[..c.nooo].iter().any(|r| r.0 == s.seq) {
                c.ooo[c.nooo] = (s.seq, s.seq.wrapping_add(n as u32));
                c.nooo += 1;
            }
            c.adv_win = CONN_BUF.saturating_sub(c.stash_len);
            s3_send_tcp_frame(&c.our_ip, &c.mac, &c.ip, c.sport, c.dport, c.seq, c.ack, 0x10, c.adv_win, &[]);
            return;
        }
        let mut end = s.seq.wrapping_add(n as u32);
        loop {
            let mut moved = false;
            let mut k = 0;
            while k < c.nooo {
                let (a, b) = c.ooo[k];
                if seq_ge(end, a) {
                    if seq_ge(b, end) && b != end {
                        end = b;
                    }
                    c.ooo[k] = c.ooo[c.nooo - 1];
                    c.nooo -= 1;
                    moved = true;
                } else {
                    k += 1;
                }
            }
            if !moved {
                break;
            }
        }
        let new = end.wrapping_sub(c.ack) as usize;
        c.total = c.total.saturating_add(new as u64);
        if !c.unbounded_in && c.total > CONN_MAX_IN {
            c.too_big = true;
            return;
        }
        c.stash_len += new;
        c.ack = end;
        ack_needed = true;
    }
    if !c.peer_fin && (s.flags & 0x01) != 0 && s.seq.wrapping_add(s.dlen as u32) == c.ack {
        c.peer_fin = true;
        c.ack = c.ack.wrapping_add(1);
        ack_needed = true;
    }
    if ack_needed {
        c.adv_win = CONN_BUF.saturating_sub(c.stash_len);
        s3_send_tcp_frame(&c.our_ip, &c.mac, &c.ip, c.sport, c.dport, c.seq, c.ack, 0x10, c.adv_win, &[]);
    }
}

#[cfg(feature = "pc")]
unsafe fn s3_matches_wan_reply(fr: &[u8], if_ip: [u8; 4], our_wan_ip: [u8; 4]) -> bool {
    let Some(ip) = crate::netparse::ipv4(fr) else { return false };
    if fr[30..34] != if_ip && fr[30..34] != our_wan_ip {
        return false;
    }
    let dns = &*addr_of!(S3_DNS);
    if dns.active && ((!dns.is_mx && dns.answer.is_none()) || (dns.is_mx && !dns.mx_done)) {
        if let Some(u) = crate::netparse::udp(fr) {
            if ip.src == dns.server && u.sport == 53 && u.dport == dns.port {
                return true;
            }
        }
    }
    if let Some(u) = crate::netparse::udp(fr) {
        if crate::afrivpn::is_vpn_udp_reply(ip.src, u.sport, u.dport) {
            return true;
        }
    }
    if let Some(s) = parse_tcp(fr) {
        let syn_ack_or_estab = (s.flags & 0x02) == 0 || (s.flags & 0x12) == 0x12;
        if syn_ack_or_estab {
            if let Some(ref s3) = *addr_of!(S3_ENG) {
                return s3.conns.iter().any(|c| {
                    c.state != S3TcpState::Free && c.sport == s.dport && c.dport == s.sport && c.ip == s.src
                });
            }
        }
    }
    false
}

#[cfg(feature = "pc")]
static mut DEMUX_AUX_BUF: [u8; 2048] = [0u8; 2048];
#[cfg(feature = "pc")]
static mut DEMUX_FWD_BUF: [u8; 1600] = [0u8; 1600];
#[cfg(feature = "pc")]
static mut DEMUX_UNVLAN_BUF: [u8; 1600] = [0u8; 1600];

/// Strip a single `802.1Q` (`0x8100`) tag into `out`; drops `0x88A8` or nested `0x8100`.
#[cfg(feature = "pc")]
fn eth_vlan_strip(fr: &[u8], out: &mut [u8; 1600]) -> Result<(Option<u16>, usize), ()> {
    if fr.len() < 14 {
        return Err(());
    }
    if fr[12] == 0x88 && fr[13] == 0xA8 {
        return Err(());
    }
    if fr[12] == 0x81 && fr[13] == 0x00 {
        if fr.len() < 18 || fr.len() - 4 > out.len() {
            return Err(());
        }
        let inner0 = fr[16];
        let inner1 = fr[17];
        if (inner0 == 0x81 && inner1 == 0x00) || (inner0 == 0x88 && inner1 == 0xA8) {
            return Err(());
        }
        let vid = u16::from_be_bytes([fr[14], fr[15]]) & 0x0FFF;
        out[0..12].copy_from_slice(&fr[0..12]);
        let n = fr.len() - 4;
        out[12..n].copy_from_slice(&fr[16..]);
        return Ok((Some(vid), n));
    }
    Ok((None, 0))
}

#[cfg(feature = "pc")]
#[inline(never)]
unsafe fn rx_demux_handle_nat(
    in_if: usize,
    wan_if: usize,
    rx_vlan: u16,
    src_mac: &[u8; 6],
    our_wan_ip: [u8; 4],
    fr: &[u8],
    work_fr: &[u8],
    rw: &crate::afriwall::NatRewrite,
) {
    if fr.len() > 1536 {
        return;
    }
    if let Some(ip) = crate::netparse::ipv4(work_fr) {
        if in_if != wan_if {
            if lan_arp_valid_for_vlan(ip.src, rx_vlan) {
                lan_arp_put_vlan(ip.src, *src_mac, in_if as u8, rx_vlan);
            }
        } else {
            arp_cache_put(ip.src, *src_mac);
        }
    }
    if let Ok(parsed) = crate::afriwall::parse_frame(fr) {
        let fwd = &mut *addr_of_mut!(DEMUX_FWD_BUF);
        let n = fr.len();
        fwd[..n].copy_from_slice(fr);
        if crate::afriwall::apply_nat_rewrite(&mut fwd[..n], &parsed, rw).is_ok() {
            let out_if = rw.out_if as usize;
            if let Some(dmac) = resolve_forward_dst_mac(out_if, rw.new_dst.0, our_wan_ip, rw.vlan) {
                let smac = {
                    let m = crate::nic::mac_of(out_if);
                    if m != [0; 6] {
                        m
                    } else if rw.vlan <= 1 {
                        afrispot_ap_bssid().unwrap_or([0; 6])
                    } else {
                        [0; 6]
                    }
                };
                fwd[0..6].copy_from_slice(&dmac);
                fwd[6..12].copy_from_slice(&smac);
                let out_len = if out_if == wan_if || rw.vlan <= 1 {
                    eth_strip_vlan_inplace(fwd, n)
                } else if parsed.vlan.is_none() {
                    eth_insert_vlan(fwd, n, rw.vlan)
                } else {
                    n
                };
                if rw.vlan <= 1 && out_if != wan_if && afrispot_ap_tx_if_match(&dmac, &fwd[..out_len]) {
                    return;
                }
                if crate::nic::slot(out_if).is_some() || out_if == 0 {
                    tx_via_sqm_or_raw(out_if, &fwd[..out_len]);
                }
            }
        }
    }
}

#[cfg(feature = "pc")]
#[inline(never)]
unsafe fn rx_demux_handle_forward(out_if: u8, our_wan_ip: [u8; 4], fr: &[u8]) {
    if fr.len() > 1536 {
        return;
    }
    if let Ok(parsed) = crate::afriwall::parse_frame(fr) {
        let fwd = &mut *addr_of_mut!(DEMUX_FWD_BUF);
        let n = fr.len();
        fwd[..n].copy_from_slice(fr);
        if forward_ttl_decrement(&mut fwd[..n], parsed.ip_off, parsed.ihl) {
            let out = out_if as usize;
            let vlan_id = parsed.vlan.unwrap_or(0);
            if let Some(dmac) = resolve_forward_dst_mac(out, parsed.dst_ip, our_wan_ip, vlan_id) {
                let smac = crate::nic::mac_of(out);
                fwd[0..6].copy_from_slice(&dmac);
                fwd[6..12].copy_from_slice(&smac);
                tx_via_sqm_or_raw(out, &fwd[..n]);
            }
        }
    }
}

/// Process one Ethernet frame entering `in_if` (`in_zone`) through the single-pass RX demuxer:
/// ARP responder/learner, AfriWall inspection/NAT/forwarding (into `AfriSqm`), DNS waiter,
/// outbound `S3Engine` connections, and inbound `SRV_ENG` sockets.
#[cfg(feature = "pc")]
#[inline(never)]
unsafe fn rx_demux_frame(in_if: usize, in_zone: crate::nic::NicZone, raw_fr: &[u8]) {
    if raw_fr.len() < 14 {
        return;
    }
    let fr: &[u8] = if (*addr_of!(AFRILINK)).is_some() {
        let (consumed, decap_len) = afrilink_on_rx(in_if, raw_fr);
        if consumed {
            return;
        }
        match decap_len {
            Some(n) if n >= 14 && n <= 1600 => {
                if let Some(io) = (*addr_of!(AFRILINK_IO)).as_deref() {
                    &io.decap_buf[..n]
                } else {
                    raw_fr
                }
            }
            _ => raw_fr,
        }
    } else {
        raw_fr
    };

    let unvlan_buf = &mut *addr_of_mut!(DEMUX_UNVLAN_BUF);
    let Ok((rx_vlan_opt, unvlan_len)) = eth_vlan_strip(fr, unvlan_buf) else {
        if let Some(ref mut fw) = *addr_of_mut!(AFRIWALL) {
            if fw.enabled {
                fw.stats.drop_malformed += 1;
            }
        }
        return;
    };
    let rx_vlan = rx_vlan_opt.unwrap_or(0);
    let work_fr: &[u8] = if rx_vlan_opt.is_some() { &unvlan_buf[..unvlan_len] } else { fr };

    // Unconditionally drop any 127.0.0.0/8 ARP or IPv4 spoof frame from an external NIC before AfriWall/S3/SRV.
    if let Some(a) = crate::netparse::arp(work_fr) {
        if a.spa[0] == 127 || a.tpa[0] == 127 {
            if let Some(ref mut fw) = *addr_of_mut!(AFRIWALL) {
                if fw.enabled {
                    fw.stats.packets_in += 1;
                    fw.stats.drop_bcp38 += 1;
                }
            }
            return;
        }
    }
    if let Some(ip) = crate::netparse::ipv4(work_fr) {
        if ip.src[0] == 127 || (work_fr.len() >= 34 && work_fr[30] == 127) {
            if let Some(ref mut fw) = *addr_of_mut!(AFRIWALL) {
                if fw.enabled {
                    fw.stats.packets_in += 1;
                    fw.stats.drop_bcp38 += 1;
                }
            }
            return;
        }
    }

    let eff_zone = match in_zone {
        crate::nic::NicZone::Wan => crate::afriwall::Zone::Wan,
        crate::nic::NicZone::Lan | crate::nic::NicZone::Dmz => match rx_vlan {
            0 | 1 | 10 => crate::afriwall::Zone::Lan,
            20 => crate::afriwall::Zone::Guest,
            30 => crate::afriwall::Zone::IoT,
            _ => return, // Drop unconfigured VLAN IDs cleanly.
        },
    };

    let our_wan_ip = srv_our_ip();
    let if_ip = afrilink_if_ip(in_if).unwrap_or_else(|| {
        if in_if == 0 {
            our_wan_ip
        } else {
            let slot_ip = crate::nic::slot(in_if).map_or([0; 4], |s| s.ip);
            if slot_ip == [0; 4] && in_zone == crate::nic::NicZone::Lan && afrispot_ap_active() {
                [192, 168, 50, 1]
            } else {
                slot_ip
            }
        }
    });
    let eff_gw_ip = match eff_zone {
        crate::afriwall::Zone::Guest => [192, 168, 60, 1],
        crate::afriwall::Zone::IoT => [192, 168, 70, 1],
        _ => if_ip,
    };
    arp_answer_on_vlan(in_if, rx_vlan, &eff_gw_ip, work_fr);

    if let Some(a) = crate::netparse::arp(work_fr) {
        if a.spa != [0; 4] {
            if in_zone == crate::nic::NicZone::Wan {
                if in_if == 0 {
                    arp_cache_put(a.spa, a.sha);
                }
            } else if lan_arp_valid_for_vlan(a.spa, rx_vlan) {
                lan_arp_put_vlan(a.spa, a.sha, in_if as u8, rx_vlan);
            }
        }
        return;
    }

    let mut src_mac = [0u8; 6];
    src_mac.copy_from_slice(&work_fr[6..12]);

    if !rx_demux_eval_wall(in_if, in_zone, eff_zone, rx_vlan, if_ip, our_wan_ip, eff_gw_ip, &src_mac, fr, work_fr) {
        return;
    }
    rx_demux_deliver_local(in_if, in_zone, rx_vlan, if_ip, our_wan_ip, eff_gw_ip, &src_mac, work_fr);
}

#[cfg(feature = "pc")]
#[inline(never)]
unsafe fn rx_demux_eval_wall(
    in_if: usize,
    in_zone: crate::nic::NicZone,
    eff_zone: crate::afriwall::Zone,
    rx_vlan: u16,
    if_ip: [u8; 4],
    our_wan_ip: [u8; 4],
    eff_gw_ip: [u8; 4],
    src_mac: &[u8; 6],
    fr: &[u8],
    work_fr: &[u8],
) -> bool {
    let eng = &mut *addr_of_mut!(SRV_ENG);
    let Some(ref mut fw) = *addr_of_mut!(AFRIWALL) else {
        return true;
    };
    if !fw.enabled {
        return true;
    }
    let wan_if = fw.wan_if as usize;
    if in_if == wan_if || in_zone == crate::nic::NicZone::Lan {
        afriwall_sync_services(fw, eng, our_wan_ip);
    }
    let now_ns = crate::timer::monotonic_ns();
    let now_ms = now_ns / 1_000_000;
    let now_s = (now_ns / 1_000_000_000) as u32;
    match fw.eval_packet(eff_zone, fr, now_ms, now_s) {
        crate::afriwall::AfriWallVerdict::PassLocal => true,
        crate::afriwall::AfriWallVerdict::Drop(crate::afriwall::DropReason::DefaultDenyWan)
            if in_zone == crate::nic::NicZone::Wan && s3_matches_wan_reply(work_fr, if_ip, our_wan_ip) => true,
        crate::afriwall::AfriWallVerdict::Drop(_) => false,
        crate::afriwall::AfriWallVerdict::SendSynCookie { seq, ack, src_ip: _, dst_ip, sport, dport } => {
            let reply_ip = if eff_gw_ip != [0; 4] { eff_gw_ip } else { our_wan_ip };
            srv_send_tcp_vlan(in_if, rx_vlan, &reply_ip, src_mac, &dst_ip, sport, dport, seq, ack, 0x12, SRV_CONN_RX_CAP, &[]);
            false
        }
        crate::afriwall::AfriWallVerdict::SynCookieAckValid => {
            if let Some(s) = parse_tcp(work_fr) {
                let reply_ip = if in_zone == crate::nic::NicZone::Lan && eff_gw_ip != [0; 4] {
                    eff_gw_ip
                } else {
                    our_wan_ip
                };
                if let Some(lid) = eng.listeners.iter().find(|l| l.used && l.port == s.dport).map(|l| l.id) {
                    afriwall_promote_syn_cookie(eng, in_if, &reply_ip, src_mac, lid, &s);
                }
            }
            false
        }
        crate::afriwall::AfriWallVerdict::NatRewrite(rw) => {
            rx_demux_handle_nat(in_if, wan_if, rx_vlan, src_mac, our_wan_ip, fr, work_fr, &rw);
            false
        }
        crate::afriwall::AfriWallVerdict::Forward { out_if, .. } => {
            rx_demux_handle_forward(out_if, our_wan_ip, fr);
            false
        }
    }
}

#[cfg(feature = "pc")]
#[inline(never)]
unsafe fn rx_demux_deliver_local(
    in_if: usize,
    in_zone: crate::nic::NicZone,
    rx_vlan: u16,
    if_ip: [u8; 4],
    our_wan_ip: [u8; 4],
    eff_gw_ip: [u8; 4],
    src_mac: &[u8; 6],
    work_fr: &[u8],
) {
    rx_demux_deliver_local_inner(in_if, in_zone, rx_vlan, if_ip, our_wan_ip, eff_gw_ip, src_mac, work_fr, true);
}

#[cfg(feature = "pc")]
#[inline(never)]
unsafe fn rx_demux_deliver_local_inner(
    in_if: usize,
    in_zone: crate::nic::NicZone,
    rx_vlan: u16,
    if_ip: [u8; 4],
    our_wan_ip: [u8; 4],
    eff_gw_ip: [u8; 4],
    src_mac: &[u8; 6],
    work_fr: &[u8],
    allow_vpn_decap: bool,
) {
    let eng = &mut *addr_of_mut!(SRV_ENG);
    let mut conn_local_ip = if in_zone == crate::nic::NicZone::Lan && eff_gw_ip != [0; 4] {
        eff_gw_ip
    } else {
        our_wan_ip
    };
    if let Some(ip) = crate::netparse::ipv4(work_fr) {
        if allow_vpn_decap {
            if let Some(u) = crate::netparse::udp(work_fr) {
                if crate::afrivpn::is_vpn_udp_reply(ip.src, u.sport, u.dport) {
                    if *addr_of!(VPN_HS_WAIT)
                        && u.payload.len() >= crate::vpn_proto::WIRE_HDR_LEN + crate::vpn_proto::WIRE_TAG_LEN
                        && u.payload[0] == crate::vpn_proto::WIRE_MAGIC
                        && u.payload[1] == crate::vpn_proto::MSG_RESP
                    {
                        *addr_of_mut!(VPN_HS_RESP) = Some(u.payload.to_vec());
                        return;
                    }
                    if let Some(inner_ip) = crate::afrivpn::decap_udp_packet(u.payload) {
                        if inner_ip.len() <= 1560 {
                            let mut inner_fr = [0u8; 1600];
                            inner_fr[0..6].copy_from_slice(&if_mac_of(in_if));
                            inner_fr[6..12].copy_from_slice(src_mac);
                            inner_fr[12] = 0x08;
                            inner_fr[13] = 0x00;
                            let flen = 14 + inner_ip.len();
                            inner_fr[14..flen].copy_from_slice(&inner_ip);
                            let tun_ip = crate::afrivpn::tun_ip_or(our_wan_ip);
                            rx_demux_deliver_local_inner(
                                in_if,
                                in_zone,
                                rx_vlan,
                                tun_ip,
                                tun_ip,
                                eff_gw_ip,
                                src_mac,
                                &inner_fr[..flen],
                                false,
                            );
                        }
                    }
                    return;
                }
            }
        }
        if work_fr.len() >= 34 {
            let dst_ip = [work_fr[30], work_fr[31], work_fr[32], work_fr[33]];
            if dst_ip != [0; 4]
                && dst_ip != [255, 255, 255, 255]
                && (in_zone == crate::nic::NicZone::Lan || (if_ip != [0; 4] && dst_ip == if_ip))
            {
                conn_local_ip = dst_ip;
            }
        }
        if in_zone == crate::nic::NicZone::Wan {
            if in_if == 0 {
                arp_cache_put(ip.src, *src_mac);
            }
        } else if lan_arp_valid_for_vlan(ip.src, rx_vlan) {
            lan_arp_put_vlan(ip.src, *src_mac, in_if as u8, rx_vlan);
        }
    }

    // Check pending S3 DNS query first if UDP/53 answer matches.
    let dns = &mut *addr_of_mut!(S3_DNS);
    if dns.active && !dns.is_mx && dns.answer.is_none() {
        match crate::dnscheck::check(work_fr, dns.server, dns.port, dns.id, &dns.q[..dns.qlen]) {
            crate::dnscheck::Verdict::Answer(a) => {
                RX_COUNT += 1;
                dns.answer = Some(a);
                return;
            }
            crate::dnscheck::Verdict::Dropped => {
                dns.dropped += 1;
                return;
            }
            crate::dnscheck::Verdict::Other => {}
        }
    } else if dns.active && dns.is_mx && !dns.mx_done {
        match crate::dnscheck::check_mx(work_fr, dns.server, dns.port, dns.id, &dns.q[..dns.qlen]) {
            crate::dnscheck::MxVerdict::Answer(opt) => {
                RX_COUNT += 1;
                dns.mx_done = true;
                if let Some((host, hlen)) = opt {
                    dns.mx_ok = true;
                    dns.mx_host = host;
                    dns.mx_len = hlen;
                }
                return;
            }
            crate::dnscheck::MxVerdict::Dropped => {
                dns.dropped += 1;
                return;
            }
            crate::dnscheck::MxVerdict::Other => {}
        }
    }

    // Local UDP sockets (`SRV_ENG`).
    if let Some(u) = crate::netparse::udp(work_fr) {
        if let Some(ip) = crate::netparse::ipv4(work_fr) {
            let dst_ip = if work_fr.len() >= 34 {
                [work_fr[30], work_fr[31], work_fr[32], work_fr[33]]
            } else {
                [0; 4]
            };
            if let Some(sock) = eng.udps.iter_mut().find(|s| s.used && s.port == u.dport) {
                if u.dport == 51821 {
                    if ip.src == [0; 4] || dst_ip == [0; 4] || rx_vlan == 20 || rx_vlan == 30 {
                        return;
                    }
                    if in_zone == crate::nic::NicZone::Wan
                        && (dst_ip == [255, 255, 255, 255]
                            || dst_ip[0] >= 224
                            || dst_ip[3] == 255
                            || is_lan_directed_broadcast(dst_ip))
                    {
                        return;
                    }
                }
                if sock.lan_only && in_zone != crate::nic::NicZone::Lan {
                    return;
                }
                RX_COUNT += 1;
                if sock.q_len < SRV_UDP_Q {
                    let pkt = &mut sock.q[sock.q_len];
                    pkt.src_ip = ip.src;
                    pkt.src_port = u.sport;
                    pkt.vlan_id = rx_vlan;
                    pkt.in_if = in_if as u8;
                    pkt.raw_len = u.payload.len();
                    let cp = u.payload.len().min(512);
                    pkt.data[..cp].copy_from_slice(&u.payload[..cp]);
                    sock.q_len += 1;
                }
            }
        }
        return;
    }

    // TCP demux across outbound `S3_ENG` connections and inbound `SRV_ENG` listeners/conns.
    let Some(s) = parse_tcp(work_fr) else { return };
    if s.src[0] == 127 || (work_fr.len() >= 34 && work_fr[30] == 127) {
        return;
    }
    if let Some(ref mut s3) = *addr_of_mut!(S3_ENG) {
        if let Some(c) = s3.conns.iter_mut().find(|c| {
            c.state != S3TcpState::Free && c.loopback_srv_id == 0 && c.sport == s.dport && c.dport == s.sport && c.ip == s.src
        }) {
            s3_handle_tcp_rx(c, work_fr, &s);
            return;
        }
    }
    srv_handle_tcp_rx(eng, in_if, rx_vlan, &conn_local_ip, src_mac, work_fr, &s);
}

#[cfg(feature = "pc")]
#[inline(never)]
unsafe fn rx_demux_poll_aux(start_if: usize, n_nics: usize) {
    let aux_buf = &mut *addr_of_mut!(DEMUX_AUX_BUF);
    for if_idx in start_if..n_nics {
        let Some(sl) = crate::nic::slot(if_idx) else { continue };
        let mut budget = 32usize;
        while budget > 0 && crate::nic::rx_ready_on(if_idx) {
            budget -= 1;
            match crate::nic::recv_on(if_idx, aux_buf) {
                Some(0) => continue,
                Some(n) => rx_demux_frame(if_idx, sl.zone, &aux_buf[..n]),
                None => break,
            }
        }
    }
}

#[cfg(feature = "pc")]
#[inline(never)]
unsafe fn rx_demux_expire_syns() {
    let eng = &mut *addr_of_mut!(SRV_ENG);
    let now = crate::timer::cycles();
    let syn_limit = 3u64.saturating_mul(crate::timer::hz().max(1));
    for c in &mut eng.conns {
        if c.state == SrvTcpState::SynRcvd && now.wrapping_sub(c.syn_cycles) > syn_limit {
            c.clear();
        }
    }
}

#[cfg(feature = "pc")]
#[inline(never)]
unsafe fn rx_demux_poll_eth0() {
    if !net_present() {
        return;
    }
    if used_idx(addr_of!(NET_RX_USED.idx)) == RX_DEMUX_CUR {
        w(NET_BASE, R_QUEUE_NOTIFY, 0);
        return;
    }
    while used_idx(addr_of!(NET_RX_USED.idx)) != RX_DEMUX_CUR {
        let slot_idx = (RX_DEMUX_CUR as usize) % QSZ;
        let elem = read_volatile(&(*addr_of!(NET_RX_USED.ring))[slot_idx]);
        RX_DEMUX_CUR = RX_DEMUX_CUR.wrapping_add(1);
        RX_RAW_COUNT += 1;
        let _slot = RxSlot(elem.id);
        let fr = rx_bytes(&elem);
        crate::nic::bump_rx(0);
        let z0 = crate::nic::slot(0).map_or(crate::nic::NicZone::Wan, |s| s.zone);
        rx_demux_frame(0, z0, fr);
    }
}

/// Authoritative Single-Pass RX Demuxer across `NET_RX_USED` (`eth0`) and auxiliary NICs (`eth1..eth7`).
#[cfg(feature = "pc")]
#[inline(never)]
pub fn rx_demux_pump() {
    // SAFETY: single-core kernel trap/shell context; exclusive ownership of `RX_DEMUX_CUR`.
    unsafe {
        rx_demux_sync_active();
        if !RX_DEMUX_ARMED {
            return;
        }
        RX_DEMUX_PASSES += 1;

        // Expire half-open SynRcvd connections older than 3 s.
        rx_demux_expire_syns();

        // 1. Drain primary `NET_RX_USED` ring (`eth0`) in a single pass with exactly one `RxSlot` per entry.
        rx_demux_poll_eth0();

        // 2. Drain secondary NIC slots `1..nic::count()` (or `0..` when no virtio-net ring exists).
        let n_nics = crate::nic::count();
        let start_if = if net_present() { 1 } else { 0 };
        if n_nics > start_if {
            rx_demux_poll_aux(start_if, n_nics);
        }

        // 3. Pump active hardware iwm SoftAP (RX + 100 ms beacons).
        afrispot_ap_pump();

        afrilink_tick();
        afrisqm_tx_flush();
    }
}

#[cfg(feature = "pc")]
struct ArpWaitGuard;
#[cfg(feature = "pc")]
impl Drop for ArpWaitGuard {
    fn drop(&mut self) {
        S3_ARP_WAIT.store(false, core::sync::atomic::Ordering::Release);
        // SAFETY: single-core kernel context.
        unsafe { rx_demux_sync_active() };
    }
}

#[cfg(feature = "pc")]
unsafe fn s3_arp_resolve_on(out_if: usize, target: &[u8; 4], our_ip: &[u8; 4]) -> Option<[u8; 6]> {
    if let Some(mac) = afrilink_resolve_mac(out_if, *target) {
        return Some(mac);
    }
    if afrilink_is_pppoe(out_if) {
        return None;
    }
    let use_lan_arp = out_if != 0 || crate::nic::slot(out_if).is_some_and(|s| s.zone == crate::nic::NicZone::Lan);
    if !use_lan_arp {
        if let Some(mac) = arp_cache_get(target) {
            return Some(mac);
        }
    } else if let Some((mac, _)) = lan_arp_get(target) {
        return Some(mac);
    }
    S3_ARP_WAIT.store(true, core::sync::atomic::Ordering::Release);
    let _guard = ArpWaitGuard;
    rx_demux_sync_active();
    let smac = if_mac_of(out_if);
    for _ in 0..3 {
        let f = arp_frame_on(smac, 1, our_ip, &[0; 6], target);
        tx_via_sqm_or_raw(out_if, &f);
        let end = tcp_rto_deadline(1000);
        let mut spins = 0u32;
        loop {
            rx_demux_pump();
            if let Some(mac) = afrilink_resolve_mac(out_if, *target) {
                return Some(mac);
            }
            if !use_lan_arp {
                if let Some(mac) = arp_cache_get(target) {
                    return Some(mac);
                }
            } else if let Some((mac, _)) = lan_arp_get(target) {
                return Some(mac);
            }
            if end == 0 || crate::timer::cycles() >= end {
                break;
            }
            spins = spins.wrapping_add(1);
            if spins & 0xFF == 0 && net_abort() {
                return None;
            }
            core::hint::spin_loop();
        }
    }
    if out_if == 0 && !use_lan_arp && (*target == DHCP_GW || *target == DHCP_SRV) && DHCP_SERVER_MAC != [0; 6] {
        arp_cache_put(*target, DHCP_SERVER_MAC);
        return Some(DHCP_SERVER_MAC);
    }
    None
}

#[cfg(feature = "pc")]
unsafe fn s3_resolve_peer(ip: [u8; 4], log_route: bool) -> Result<([u8; 4], [u8; 6]), ConnErr> {
    if !net_present() && crate::nic::count() == 0 {
        return Err(ConnErr::NoRoute);
    }
    if let Some((lif, our_ip, _)) = lan_out_if_for(ip) {
        let mac = if let Some((m, _, _)) = lan_arp_get_full_vlan(&ip, 0) {
            m
        } else {
            let Some(m) = s3_arp_resolve_on(lif, &ip, &our_ip) else {
                if net_abort() {
                    return Err(ConnErr::Stopped);
                }
                crate::kprintln!(
                    "[net] conn: no route to {}.{}.{}.{} (LAN peer did not answer ARP)",
                    ip[0], ip[1], ip[2], ip[3]
                );
                return Err(ConnErr::NoRoute);
            };
            lan_arp_put_vlan(ip, m, lif as u8, 0);
            m
        };
        if log_route {
            crate::kprintln!(
                "[net] from {}.{}.{}.{}, lan peer {}.{}.{}.{} is at {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                our_ip[0], our_ip[1], our_ip[2], our_ip[3],
                ip[0], ip[1], ip[2], ip[3],
                mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
            );
        }
        return Ok((our_ip, mac));
    }
    if !DHCP_HAVE && !afrilink_enabled() {
        rx_reclaim();
        if !dhcp_stoppable() {
            let why = if net_abort() { "stopped before the route was open" } else { "no address from the router" };
            crate::kprintln!("[net] conn: no route to {}.{}.{}.{} ({})", ip[0], ip[1], ip[2], ip[3], why);
            return Err(ConnErr::NoRoute);
        }
        RX_DEMUX_CUR = used_idx(addr_of!(NET_RX_USED.idx));
    }
    let out_if = afrilink_out_if_for(ip);
    let (our_ip, mask, gw) = afrilink_route_cfg(out_if).unwrap_or((DHCP_IP, DHCP_MASK, DHCP_GW));
    if our_ip == [0; 4] {
        crate::kprintln!("[net] conn: no route to {}.{}.{}.{} (no address)", ip[0], ip[1], ip[2], ip[3]);
        return Err(ConnErr::NoRoute);
    }
    let on_link = mask != [0; 4] && (0..4).all(|i| ip[i] & mask[i] == our_ip[i] & mask[i]);
    let hop = if on_link { ip } else { gw };
    let mac = if let Some(m) = afrilink_resolve_mac(out_if, ip) {
        m
    } else {
        if hop == [0; 4] {
            crate::kprintln!("[net] conn: no route to {}.{}.{}.{} (no router)", ip[0], ip[1], ip[2], ip[3]);
            return Err(ConnErr::NoRoute);
        }
        let Some(m) = s3_arp_resolve_on(out_if, &hop, &our_ip) else {
            if net_abort() {
                return Err(ConnErr::Stopped);
            }
            crate::kprintln!(
                "[net] conn: no route to {}.{}.{}.{} (the next hop did not answer ARP)",
                ip[0], ip[1], ip[2], ip[3]
            );
            return Err(ConnErr::NoRoute);
        };
        m
    };
    if log_route {
        crate::kprintln!(
            "[net] from {}.{}.{}.{}, {} {}.{}.{}.{} is at {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            our_ip[0], our_ip[1], our_ip[2], our_ip[3],
            if on_link { "server" } else { "router" },
            hop[0], hop[1], hop[2], hop[3],
            mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
        );
    }
    Ok((our_ip, mac))
}

#[cfg(feature = "pc")]
pub fn s3_set_unbounded_in(id: u32, yes: bool) {
    // SAFETY: single-core kernel context.
    unsafe {
        if let Some(eng) = (*addr_of_mut!(S3_ENG)).as_deref_mut() {
            if let Some(c) = eng.find_mut(id) {
                c.unbounded_in = yes;
            }
        }
    }
}

#[cfg(feature = "pc")]
pub fn s3_dial_start(ip: [u8; 4], port: u16, log_route: bool) -> Result<u32, ConnErr> {
    s3_dial_start_inner(ip, port, log_route, false)
}

#[cfg(feature = "pc")]
fn s3_dial_start_inner(ip: [u8; 4], port: u16, log_route: bool, force_proxy: bool) -> Result<u32, ConnErr> {
    if port == 0 {
        return Err(ConnErr::NoRoute);
    }
    // SAFETY: single-core kernel context.
    unsafe {
        if !force_proxy && ip[0] == 127 {
            if ip != [127, 0, 0, 1] {
                return Err(ConnErr::NoRoute);
            }
            let srv_eng = &mut *addr_of_mut!(SRV_ENG);
            let Some(listener_id) = srv_eng.listeners.iter().find(|l| l.used && l.port == port).map(|l| l.id) else {
                return Err(ConnErr::Refused);
            };
            let Some(srv_slot) = srv_eng.conns.iter().position(|c| c.state == SrvTcpState::Free) else {
                return Err(ConnErr::Busy);
            };
            let Some(s3_eng) = s3_eng_or_init() else {
                return Err(ConnErr::Busy);
            };
            let s3_slot = if let Some(idx) = s3_eng.conns.iter().position(|c| c.state == S3TcpState::Free) {
                idx
            } else if s3_eng.conns.len() < S3_MAX_SOCKETS {
                if s3_eng.conns.try_reserve(1).is_err() {
                    return Err(ConnErr::Busy);
                }
                s3_eng.conns.push(S3Conn::empty());
                s3_eng.conns.len() - 1
            } else {
                return Err(ConnErr::Busy);
            };
            let s3_id = s3_eng.next_id;
            s3_eng.next_id = s3_eng.next_id.wrapping_add(1).max(1);
            let srv_id = srv_eng.next_id;
            srv_eng.next_id = srv_eng.next_id.wrapping_add(1).max(1);
            let mut rbuf = [0u8; 2];
            let rand_u16 = if crate::rng::fill_secret(&mut rbuf).is_ok() {
                u16::from_le_bytes(rbuf)
            } else {
                crate::rng::next_u32() as u16
            };
            let mut sport = 41000u16 + (rand_u16 % 20000);
            for _ in 0..64 {
                if !s3_eng.conns.iter().any(|c| c.state != S3TcpState::Free && c.sport == sport) {
                    break;
                }
                sport = 41000 + ((sport - 41000 + 1) % 20000);
            }

            let sc = &mut srv_eng.conns[srv_slot];
            sc.clear();
            sc.state = SrvTcpState::Established;
            sc.id = srv_id;
            sc.listener_id = listener_id;
            sc.accepted = false;
            sc.local_port = port;
            sc.local_ip = [127, 0, 0, 1];
            sc.peer_ip = [127, 0, 0, 1];
            sc.peer_port = sport;
            sc.loopback_s3_id = s3_id;
            srv_sync_active(srv_eng);

            let c = &mut s3_eng.conns[s3_slot];
            *c = S3Conn::empty();
            c.id = s3_id;
            c.state = S3TcpState::Established;
            c.our_ip = [127, 0, 0, 1];
            c.ip = [127, 0, 0, 1];
            c.sport = sport;
            c.dport = port;
            c.loopback_srv_id = srv_id;
            rx_demux_sync_active();
            return Ok(s3_id);
        }
        let proxy_cfg = if force_proxy || crate::afrivpn::stream_should_proxy(ip) {
            crate::afrivpn::stream_proxy_target()
        } else {
            None
        };
        let (dial_ip, dial_port, pkind, pstep, pdst_ip, pdst_port) = if let Some((pk, ep_ip, ep_port, _, _)) = proxy_cfg {
            (ep_ip, ep_port, pk as u8, 1u8, ip, port)
        } else {
            (ip, port, 0u8, 0u8, [0; 4], 0u16)
        };
        let noise_enc = pkind == 0 && crate::afrivpn::noise_should_encap(dial_ip);
        if !noise_enc && pkind == 0 && crate::afrivpn::killswitch_blocks_egress(dial_ip, false, false) {
            return Err(ConnErr::NoRoute);
        }
        let (our_ip, mac) = if noise_enc {
            let (ep_ip, _) = crate::afrivpn::endpoint();
            let (wan_ip, ep_mac) = s3_resolve_peer(ep_ip, log_route)?;
            (crate::afrivpn::tun_ip_or(wan_ip), ep_mac)
        } else {
            s3_resolve_peer(dial_ip, log_route)?
        };
        let Some(eng) = s3_eng_or_init() else {
            return Err(ConnErr::Busy);
        };
        let slot_idx = if let Some(idx) = eng.conns.iter().position(|c| c.state == S3TcpState::Free) {
            idx
        } else if eng.conns.len() < S3_MAX_SOCKETS {
            if eng.conns.try_reserve(1).is_err() {
                return Err(ConnErr::Busy);
            }
            eng.conns.push(S3Conn::empty());
            eng.conns.len() - 1
        } else {
            return Err(ConnErr::Busy);
        };

        let mut sport: u16 = crate::afrivpn::next_ephemeral_port(crate::rng::next_u32());
        let tp = crate::afrivpn::tcp_params();
        let span = (tp.sport_max.saturating_sub(tp.sport_min) as u16).max(1);
        for _ in 0..32 {
            if !eng.conns.iter().any(|c| c.state != S3TcpState::Free && c.sport == sport) {
                break;
            }
            sport = tp.sport_min + (sport.wrapping_sub(tp.sport_min).wrapping_add(1)) % span;
        }
        let iss = crate::rng::next_u32();
        let id = eng.next_id;
        eng.next_id = eng.next_id.wrapping_add(1).max(1);
        let c = &mut eng.conns[slot_idx];
        *c = S3Conn::empty();
        c.id = id;
        c.state = S3TcpState::SynSent;
        c.our_ip = our_ip;
        c.ip = dial_ip;
        c.mac = mac;
        c.sport = sport;
        c.dport = dial_port;
        c.seq = iss.wrapping_add(1);
        c.acked = iss;
        c.dial_rto_ms = TCP_RTO_MS;
        c.dial_rto_at = tcp_rto_deadline(TCP_RTO_MS);
        c.proxy_kind = pkind;
        c.proxy_step = pstep;
        c.proxy_dst_ip = pdst_ip;
        c.proxy_dst_port = pdst_port;

        rx_demux_sync_active();
        s3_send_tcp_frame(&our_ip, &mac, &dial_ip, sport, dial_port, iss, 0, 0x02, CONN_BUF, &[]);
        Ok(id)
    }
}

#[cfg(feature = "pc")]
pub fn s3_dial_poll(id: u32) -> Option<Result<(), ConnErr>> {
    // SAFETY: single-core kernel context.
    unsafe {
        let is_lb = (*addr_of!(S3_ENG))
            .as_ref()
            .and_then(|e| e.conns.iter().find(|c| c.state != S3TcpState::Free && c.id == id))
            .is_some_and(|c| c.loopback_srv_id != 0 || c.ip == [127, 0, 0, 1]);
        if !is_lb {
            rx_demux_pump();
        }
        enum ProxyAct { Wait, Ready, Fail, Timeout, SendSocksGreet, SendSocksConn, SendHttpConn }
        let mut pdst_ip = [0u8; 4];
        let mut pdst_port = 0u16;
        let act_opt: Option<ProxyAct> = {
            let Some(eng) = (*addr_of_mut!(S3_ENG)).as_deref_mut() else {
                return Some(Err(ConnErr::NotOpen));
            };
            let Some(c) = eng.find_mut(id) else {
                return Some(Err(ConnErr::NotOpen));
            };
            if c.state == S3TcpState::Established {
                if c.proxy_step == 0 {
                    Some(ProxyAct::Ready)
                } else {
                    pdst_ip = c.proxy_dst_ip;
                    pdst_port = c.proxy_dst_port;
                    let act = match (c.proxy_kind, c.proxy_step) {
                        (2, 1) => {
                            c.proxy_step = 2;
                            c.dial_rto_at = tcp_rto_deadline(5000);
                            ProxyAct::SendSocksGreet
                        }
                        (2, 2) => {
                            if c.stash_len >= 2 {
                                let rep = &c.stash[c.stash_at..c.stash_at + 2];
                                if crate::vpn_proto::parse_socks5_method(rep) == Ok(0x00) {
                                    c.stash_at += 2;
                                    c.stash_len -= 2;
                                    if c.stash_len == 0 { c.stash_at = 0; }
                                    c.adv_win = CONN_BUF.saturating_sub(c.stash_len);
                                    c.proxy_step = 3;
                                    c.dial_rto_at = tcp_rto_deadline(5000);
                                    ProxyAct::SendSocksConn
                                } else {
                                    ProxyAct::Fail
                                }
                            } else if c.peer_fin || c.peer_rst {
                                ProxyAct::Fail
                            } else if c.dial_rto_at != 0 && crate::timer::cycles() >= c.dial_rto_at {
                                ProxyAct::Timeout
                            } else {
                                ProxyAct::Wait
                            }
                        }
                        (2, 3) => {
                            if c.stash_len >= 7 {
                                let rep = &c.stash[c.stash_at..c.stash_at + c.stash_len];
                                match crate::vpn_proto::parse_socks5_reply(rep) {
                                    Ok(used) => {
                                        c.stash_at += used;
                                        c.stash_len -= used;
                                        if c.stash_len == 0 { c.stash_at = 0; }
                                        c.adv_win = CONN_BUF.saturating_sub(c.stash_len);
                                        c.proxy_step = 0;
                                        ProxyAct::Ready
                                    }
                                    Err(crate::vpn_proto::VpnErr::Malformed) if !c.peer_fin && c.stash_len < 64 => ProxyAct::Wait,
                                    Err(_) => ProxyAct::Fail,
                                }
                            } else if c.peer_fin || c.peer_rst {
                                ProxyAct::Fail
                            } else if c.dial_rto_at != 0 && crate::timer::cycles() >= c.dial_rto_at {
                                ProxyAct::Timeout
                            } else {
                                ProxyAct::Wait
                            }
                        }
                        (3, 1) => {
                            c.proxy_step = 2;
                            c.dial_rto_at = tcp_rto_deadline(5000);
                            ProxyAct::SendHttpConn
                        }
                        (3, 2) => {
                            if c.stash_len > 0 {
                                let rep = &c.stash[c.stash_at..c.stash_at + c.stash_len];
                                match crate::vpn_proto::parse_http_connect_reply(rep) {
                                    Ok(Some(used)) => {
                                        c.stash_at += used;
                                        c.stash_len -= used;
                                        if c.stash_len == 0 { c.stash_at = 0; }
                                        c.adv_win = CONN_BUF.saturating_sub(c.stash_len);
                                        c.proxy_step = 0;
                                        ProxyAct::Ready
                                    }
                                    Ok(None) if !c.peer_fin => ProxyAct::Wait,
                                    _ => ProxyAct::Fail,
                                }
                            } else if c.peer_fin || c.peer_rst {
                                ProxyAct::Fail
                            } else if c.dial_rto_at != 0 && crate::timer::cycles() >= c.dial_rto_at {
                                ProxyAct::Timeout
                            } else {
                                ProxyAct::Wait
                            }
                        }
                        _ => ProxyAct::Fail,
                    };
                    if matches!(act, ProxyAct::Fail | ProxyAct::Timeout) || (matches!(act, ProxyAct::Wait) && net_abort()) {
                        c.release();
                        s3_shrink_if_idle();
                    }
                    Some(act)
                }
            } else {
                None
            }
        };
        if let Some(act) = act_opt {
            match act {
                ProxyAct::Ready => return Some(Ok(())),
                ProxyAct::Fail => return Some(Err(ConnErr::Refused)),
                ProxyAct::Timeout => return Some(Err(ConnErr::NoReply)),
                ProxyAct::Wait => {
                    if net_abort() {
                        return Some(Err(ConnErr::Stopped));
                    }
                    return None;
                }
                ProxyAct::SendSocksGreet => {
                    let mut g = [0u8; 4];
                    let glen = crate::vpn_proto::build_socks5_greeting(false, &mut g);
                    if s3_send_seg(id, &g[..glen]).is_err() {
                        return Some(Err(ConnErr::Refused));
                    }
                    return None;
                }
                ProxyAct::SendSocksConn => {
                    let mut req = [0u8; 10];
                    let rlen = crate::vpn_proto::build_socks5_connect_ipv4(pdst_ip, pdst_port, &mut req);
                    if s3_send_seg(id, &req[..rlen]).is_err() {
                        return Some(Err(ConnErr::Refused));
                    }
                    return None;
                }
                ProxyAct::SendHttpConn => {
                    let mut req = [0u8; 256];
                    let Some(rlen) = crate::vpn_proto::build_http_connect(pdst_ip, pdst_port, &[], &mut req) else {
                        return Some(Err(ConnErr::Refused));
                    };
                    if s3_send_seg(id, &req[..rlen]).is_err() {
                        return Some(Err(ConnErr::Refused));
                    }
                    return None;
                }
            }
        }
        let Some(eng) = (*addr_of_mut!(S3_ENG)).as_deref_mut() else {
            return Some(Err(ConnErr::NotOpen));
        };
        let Some(c) = eng.find_mut(id) else {
            return Some(Err(ConnErr::NotOpen));
        };
        if c.peer_rst {
            c.release();
            s3_shrink_if_idle();
            return Some(Err(ConnErr::Refused));
        }
        if c.dial_rto_at != 0 && crate::timer::cycles() >= c.dial_rto_at {
            if c.dial_retx >= TCP_MAX_RETX {
                c.release();
                s3_shrink_if_idle();
                return Some(Err(ConnErr::NoReply));
            }
            c.dial_retx += 1;
            let iss = c.seq.wrapping_sub(1);
            s3_send_tcp_frame(&c.our_ip, &c.mac, &c.ip, c.sport, c.dport, iss, 0, 0x02, CONN_BUF, &[]);
            c.dial_rto_ms = c.dial_rto_ms.saturating_mul(2);
            c.dial_rto_at = tcp_rto_deadline(c.dial_rto_ms);
        }
        if net_abort() {
            c.release();
            s3_shrink_if_idle();
            return Some(Err(ConnErr::Stopped));
        }
        None
    }
}

#[cfg(feature = "pc")]
pub fn s3_dial_with_log(ip: [u8; 4], port: u16, log_route: bool) -> Result<u32, ConnErr> {
    let id = s3_dial_start(ip, port, log_route)?;
    loop {
        if let Some(res) = s3_dial_poll(id) {
            return res.map(|()| id);
        }
        core::hint::spin_loop();
    }
}

#[cfg(feature = "pc")]
pub fn s3_dial(ip: [u8; 4], port: u16) -> Result<u32, ConnErr> {
    s3_dial_with_log(ip, port, false)
}

#[cfg(feature = "pc")]
fn s3_dial_via_proxy(ip: [u8; 4], port: u16) -> Result<u32, ConnErr> {
    let id = s3_dial_start_inner(ip, port, false, true)?;
    loop {
        if let Some(res) = s3_dial_poll(id) {
            return res.map(|()| id);
        }
        core::hint::spin_loop();
    }
}

#[cfg(feature = "pc")]
pub fn s3_send_chunked(id: u32, data: &[u8]) -> Result<usize, ConnErr> {
    if data.is_empty() || data.len() > TCP_SEND_MAX {
        return Err(ConnErr::NotOpen);
    }
    let mss = unsafe {
        let Some(eng) = (*addr_of!(S3_ENG)).as_ref() else {
            return Err(ConnErr::NotOpen);
        };
        let Some(c) = eng.conns.iter().find(|c| c.state != S3TcpState::Free && c.id == id) else {
            return Err(ConnErr::NotOpen);
        };
        let out_if = afrilink_out_if_for(c.ip);
        if crate::afrivpn::noise_should_encap(c.ip) {
            1360
        } else if afrilink_is_pppoe(out_if) {
            1452
        } else {
            CONN_SEG
        }
    };
    let mut off = 0usize;
    while off < data.len() {
        let end = (off + mss).min(data.len());
        match s3_send_seg(id, &data[off..end]) {
            Ok(sent) => off += sent,
            Err(e) => {
                if off > 0 {
                    return Ok(off);
                }
                return Err(e);
            }
        }
    }
    Ok(off)
}

#[cfg(feature = "pc")]
pub fn s3_send(id: u32, data: &[u8]) -> Result<usize, ConnErr> {
    if data.is_empty() || data.len() > TCP_MAX_PAYLOAD {
        return Err(ConnErr::NotOpen);
    }
    s3_send_seg(id, data)
}

#[cfg(feature = "pc")]
fn s3_send_seg(id: u32, data: &[u8]) -> Result<usize, ConnErr> {
    if data.is_empty() || data.len() > CONN_SEG {
        return Err(ConnErr::NotOpen);
    }
    // SAFETY: single-core kernel context.
    unsafe {
        let Some(eng) = (*addr_of_mut!(S3_ENG)).as_deref_mut() else {
            return Err(ConnErr::NotOpen);
        };
        let Some(c) = eng.find_mut(id) else {
            return Err(ConnErr::NotOpen);
        };
        if c.state != S3TcpState::Established {
            return Err(ConnErr::NotOpen);
        }
        if c.loopback_srv_id != 0 || c.ip == [127, 0, 0, 1] {
            let srv_id = c.loopback_srv_id;
            if srv_id == 0 || c.peer_rst || c.peer_fin {
                if c.peer_rst {
                    c.release();
                    s3_shrink_if_idle();
                }
                return Err(ConnErr::PeerReset);
            }
            let srv_eng = &mut *addr_of_mut!(SRV_ENG);
            let Some(sc) = srv_eng.conns.iter_mut().find(|sc| sc.state == SrvTcpState::Established && sc.id == srv_id) else {
                return Err(ConnErr::PeerReset);
            };
            if sc.rx_len + data.len() > SRV_CONN_RX_CAP {
                return Err(ConnErr::Busy);
            }
            sc.rx_buf[sc.rx_len..sc.rx_len + data.len()].copy_from_slice(data);
            sc.rx_len += data.len();
            return Ok(data.len());
        }
        let seq = c.seq;
        let want = seq.wrapping_add(data.len() as u32);
        c.seq = want;
        c.adv_win = CONN_BUF.saturating_sub(c.stash_len);
        s3_send_tcp_frame(&c.our_ip, &c.mac, &c.ip, c.sport, c.dport, seq, c.ack, 0x18, c.adv_win, data);

        let mut rto_ms = TCP_RTO_MS;
        let mut rto_at = tcp_rto_deadline(rto_ms);
        let mut retx = 0u32;
        let mut spins = 0u32;
        loop {
            rx_demux_pump();
            let Some(eng) = (*addr_of_mut!(S3_ENG)).as_deref_mut() else {
                return Err(ConnErr::NotOpen);
            };
            let Some(c) = eng.find_mut(id) else {
                return Err(ConnErr::PeerReset);
            };
            if c.peer_rst {
                c.release();
                s3_shrink_if_idle();
                return Err(ConnErr::PeerReset);
            }
            if c.too_big && !c.unbounded_in {
                s3_reset(id, "past 4 MiB");
                return Err(ConnErr::TooBig);
            }
            if seq_ge(c.acked, want) {
                return Ok(data.len());
            }
            if rto_at != 0 && crate::timer::cycles() >= rto_at {
                if retx >= TCP_MAX_RETX {
                    crate::kprintln!("[net] conn: {} byte(s) unacknowledged after {} resends", data.len(), retx);
                    s3_reset(id, "the peer is gone");
                    return Err(ConnErr::NoReply);
                }
                retx += 1;
                c.adv_win = CONN_BUF.saturating_sub(c.stash_len);
                s3_send_tcp_frame(&c.our_ip, &c.mac, &c.ip, c.sport, c.dport, seq, c.ack, 0x18, c.adv_win, data);
                rto_ms = rto_ms.saturating_mul(2);
                rto_at = tcp_rto_deadline(rto_ms);
            }
            spins = spins.wrapping_add(1);
            if spins & 0xFF == 0 && net_abort() {
                return Err(ConnErr::Stopped);
            }
            core::hint::spin_loop();
        }
    }
}

#[cfg(feature = "pc")]
pub fn s3_try_recv(id: u32, out: &mut [u8]) -> Result<Option<usize>, ConnErr> {
    // SAFETY: single-core kernel context.
    unsafe {
        let is_lb = (*addr_of!(S3_ENG))
            .as_ref()
            .and_then(|e| e.conns.iter().find(|c| c.state != S3TcpState::Free && c.id == id))
            .is_some_and(|c| c.loopback_srv_id != 0 || c.ip == [127, 0, 0, 1]);
        if !is_lb {
            rx_demux_pump();
        }
        let Some(eng) = (*addr_of_mut!(S3_ENG)).as_deref_mut() else {
            return Err(ConnErr::NotOpen);
        };
        let Some(c) = eng.find_mut(id) else {
            return Err(ConnErr::NotOpen);
        };
        if c.too_big && !c.unbounded_in {
            s3_reset(id, "past 4 MiB");
            return Err(ConnErr::TooBig);
        }
        if c.stash_len > 0 {
            let n = c.stash_len.min(out.len());
            out[..n].copy_from_slice(&c.stash[c.stash_at..c.stash_at + n]);
            c.stash_at += n;
            c.stash_len -= n;
            if c.stash_len == 0 && c.nooo == 0 {
                c.stash_at = 0;
            }
            if c.loopback_srv_id == 0 && c.ip != [127, 0, 0, 1] && c.adv_win < 2 * 1460 && CONN_BUF - c.stash_len >= 2 * 1460 && !c.peer_fin {
                c.adv_win = CONN_BUF.saturating_sub(c.stash_len);
                s3_send_tcp_frame(&c.our_ip, &c.mac, &c.ip, c.sport, c.dport, c.seq, c.ack, 0x10, c.adv_win, &[]);
            }
            return Ok(Some(n));
        }
        if c.peer_rst {
            c.release();
            s3_shrink_if_idle();
            return Err(ConnErr::PeerReset);
        }
        if c.peer_fin {
            return Ok(Some(0));
        }
        Ok(None)
    }
}

#[cfg(feature = "pc")]
pub fn s3_recv(id: u32, out: &mut [u8]) -> Result<usize, ConnErr> {
    let mut spins = 0u32;
    loop {
        match s3_try_recv(id, out)? {
            Some(n) => return Ok(n),
            None => {
                spins = spins.wrapping_add(1);
                if spins & 0xFF == 0 && net_abort() {
                    return Err(ConnErr::Stopped);
                }
                core::hint::spin_loop();
            }
        }
    }
}

#[cfg(feature = "pc")]
pub fn s3_reset(id: u32, why: &str) {
    // SAFETY: single-core kernel context.
    unsafe {
        let Some(eng) = (*addr_of_mut!(S3_ENG)).as_deref_mut() else {
            return;
        };
        let Some(c) = eng.find_mut(id) else {
            return;
        };
        if c.loopback_srv_id != 0 || c.ip == [127, 0, 0, 1] {
            let srv_id = c.loopback_srv_id;
            if srv_id != 0 {
                let srv_eng = &mut *addr_of_mut!(SRV_ENG);
                if let Some(sc) = srv_eng.conns.iter_mut().find(|sc| sc.state != SrvTcpState::Free && sc.id == srv_id) {
                    sc.peer_rst = true;
                    sc.loopback_s3_id = 0;
                }
            }
            c.release();
            if eng.legacy_id == id {
                eng.legacy_id = 0;
            }
            s3_shrink_if_idle();
            return;
        }
        s3_send_tcp_frame(&c.our_ip, &c.mac, &c.ip, c.sport, c.dport, c.seq, c.ack, 0x14, 0, &[]);
        tx_settle();
        crate::kprintln!("[net] conn to {}.{}.{}.{}:{} reset ({})", c.ip[0], c.ip[1], c.ip[2], c.ip[3], c.dport, why);
        c.release();
        if eng.legacy_id == id {
            eng.legacy_id = 0;
        }
        s3_shrink_if_idle();
    }
}

#[cfg(feature = "pc")]
pub fn s3_close(id: u32) {
    // SAFETY: single-core kernel context.
    unsafe {
        let Some(eng) = (*addr_of_mut!(S3_ENG)).as_deref_mut() else {
            return;
        };
        let Some(c) = eng.find_mut(id) else {
            return;
        };
        if c.loopback_srv_id != 0 || c.ip == [127, 0, 0, 1] {
            let srv_id = c.loopback_srv_id;
            if srv_id != 0 {
                let srv_eng = &mut *addr_of_mut!(SRV_ENG);
                if let Some(sc) = srv_eng.conns.iter_mut().find(|sc| sc.state != SrvTcpState::Free && sc.id == srv_id) {
                    sc.peer_fin = true;
                    sc.loopback_s3_id = 0;
                }
            }
            c.release();
            if eng.legacy_id == id {
                eng.legacy_id = 0;
            }
            s3_shrink_if_idle();
            return;
        }
        c.stash_len = 0;
        let seq = c.seq;
        s3_send_tcp_frame(&c.our_ip, &c.mac, &c.ip, c.sport, c.dport, seq, c.ack, 0x11, 0, &[]);
        c.seq = seq.wrapping_add(1);
        let want = c.seq;
        let t0 = crate::timer::cycles();
        let end = tcp_rto_deadline(200);
        loop {
            rx_demux_pump();
            let Some(eng2) = (*addr_of_mut!(S3_ENG)).as_deref_mut() else {
                return;
            };
            let Some(c2) = eng2.find_mut(id) else {
                return;
            };
            if c2.peer_rst {
                c2.release();
                if eng2.legacy_id == id {
                    eng2.legacy_id = 0;
                }
                s3_shrink_if_idle();
                return;
            }
            c2.stash_len = 0;
            if seq_ge(c2.acked, want) && c2.peer_fin {
                let ms = crate::timer::cycles().saturating_sub(t0) * 1000 / crate::timer::hz().max(1);
                crate::kprintln!("[net] conn to {}.{}.{}.{}:{} closed in {} ms", c2.ip[0], c2.ip[1], c2.ip[2], c2.ip[3], c2.dport, ms);
                c2.release();
                if eng2.legacy_id == id {
                    eng2.legacy_id = 0;
                }
                s3_shrink_if_idle();
                return;
            }
            if end == 0 || crate::timer::cycles() >= end {
                s3_reset(id, "no FIN back in 200 ms");
                return;
            }
            core::hint::spin_loop();
        }
    }
}

#[cfg(feature = "pc")]
fn s3_legacy_open() -> bool {
    // SAFETY: single-core kernel context.
    unsafe { (*addr_of!(S3_ENG)).as_ref().is_some_and(|e| e.legacy_id != 0 && s3_is_open(e.legacy_id)) }
}

#[cfg(feature = "pc")]
fn s3_legacy_dial(ip: [u8; 4], port: u16) -> Result<(), ConnErr> {
    if s3_legacy_open() {
        return Err(ConnErr::Busy);
    }
    let id = s3_dial_with_log(ip, port, true)?;
    // SAFETY: single-core kernel context.
    unsafe {
        if let Some(eng) = (*addr_of_mut!(S3_ENG)).as_deref_mut() {
            eng.legacy_id = id;
        }
    }
    Ok(())
}

#[cfg(feature = "pc")]
fn s3_legacy_send(data: &[u8]) -> Result<usize, ConnErr> {
    let id = unsafe { (*addr_of!(S3_ENG)).as_ref().map_or(0, |e| e.legacy_id) };
    if id == 0 {
        return Err(ConnErr::NotOpen);
    }
    s3_send(id, data)
}

#[cfg(feature = "pc")]
fn s3_legacy_recv(out: &mut [u8]) -> Result<usize, ConnErr> {
    let id = unsafe { (*addr_of!(S3_ENG)).as_ref().map_or(0, |e| e.legacy_id) };
    if id == 0 {
        return Err(ConnErr::NotOpen);
    }
    s3_recv(id, out)
}

#[cfg(feature = "pc")]
fn s3_legacy_reset(why: &str) {
    let id = unsafe { (*addr_of!(S3_ENG)).as_ref().map_or(0, |e| e.legacy_id) };
    if id != 0 {
        s3_reset(id, why);
    }
}

#[cfg(feature = "pc")]
fn s3_legacy_close() {
    let id = unsafe { (*addr_of!(S3_ENG)).as_ref().map_or(0, |e| e.legacy_id) };
    if id != 0 {
        s3_close(id);
    }
}

#[cfg(feature = "pc")]
unsafe fn s3_dns_ask_inner(out_if: usize, name: &str, our_ip: [u8; 4], mac: [u8; 6], server: [u8; 4], id: u16, port: u16) -> Option<Option<[u8; 4]>> {
    use crate::dnscheck;
    let mut q = [0u8; 260];
    let qlen = dnscheck::question(name, &mut q)?;
    let mut msg = [0u8; dnscheck::QUERY_MAX];
    let mlen = dnscheck::query(id, &q[..qlen], &mut msg);
    let mut fr = [0u8; 14 + 20 + 8 + dnscheck::QUERY_MAX];
    fr[..6].copy_from_slice(&mac);
    fr[6..12].copy_from_slice(&if_mac_of(out_if));
    fr[12] = 0x08;
    let total = 20 + 8 + mlen;
    fr[14] = 0x45;
    fr[16] = (total >> 8) as u8;
    fr[17] = total as u8;
    fr[22] = 64;
    fr[23] = 17;
    fr[26..30].copy_from_slice(&our_ip);
    fr[30..34].copy_from_slice(&server);
    let ipck = inet_checksum(&fr[14..34]);
    fr[24] = (ipck >> 8) as u8;
    fr[25] = ipck as u8;
    let ulen = 8 + mlen;
    fr[34] = (port >> 8) as u8;
    fr[35] = port as u8;
    fr[36] = 0;
    fr[37] = 53;
    fr[38] = (ulen >> 8) as u8;
    fr[39] = ulen as u8;
    fr[42..42 + mlen].copy_from_slice(&msg[..mlen]);
    let flen = 42 + mlen;
    let mut pseudo = [0u8; 12];
    pseudo[0..4].copy_from_slice(&our_ip);
    pseudo[4..8].copy_from_slice(&server);
    pseudo[9] = 17;
    pseudo[10] = (ulen >> 8) as u8;
    pseudo[11] = ulen as u8;
    let mut usum = inet_sum_add(0, &pseudo);
    usum = inet_sum_add(usum, &fr[34..flen]);
    let uck = match inet_sum_fold(usum) {
        0 => 0xFFFF,
        c => c,
    };
    fr[40] = (uck >> 8) as u8;
    fr[41] = uck as u8;

    let pending = &mut *addr_of_mut!(S3_DNS);
    pending.active = true;
    pending.is_mx = false;
    pending.server = server;
    pending.port = port;
    pending.id = id;
    pending.q[..qlen].copy_from_slice(&q[..qlen]);
    pending.qlen = qlen;
    pending.answer = None;
    pending.mx_done = false;
    pending.mx_ok = false;
    pending.dropped = 0;
    rx_demux_sync_active();

    for _ in 0..2 {
        if crate::afrivpn::noise_should_encap(server)
            || (crate::afrivpn::noise_active() && server == crate::afrivpn::tun_dns_ip())
        {
            if let Some(enc) = crate::afrivpn::encap_ip_packet(&fr[14..flen]) {
                let (ep_ip, ep_port) = crate::afrivpn::endpoint();
                let lport = crate::afrivpn::local_udp_port();
                let ep_if = afrilink_out_if_for(ep_ip);
                let wan_ip = afrilink_route_cfg(ep_if).map_or(DHCP_IP, |t| t.0);
                let wan_mac = if_mac_of(ep_if);
                let _ = vpn_tx_outer_udp(ep_if, &wan_mac, wan_ip, &mac, ep_ip, lport, ep_port, &enc);
            }
        } else {
            tx_via_sqm_or_raw(out_if, &fr[..flen]);
        }
        crate::kprintln!(
            "[net] dns query {} -> {}.{}.{}.{}:53 (UDP) from {}.{}.{}.{}",
            name, server[0], server[1], server[2], server[3], our_ip[0], our_ip[1], our_ip[2], our_ip[3]
        );
        let end = tcp_rto_deadline(2000);
        let mut spins = 0u32;
        loop {
            rx_demux_pump();
            if let Some(a) = pending.answer {
                let d = pending.dropped;
                pending.active = false;
                rx_demux_sync_active();
                if d > 0 {
                    crate::kprintln!("[net] dns: {} answers dropped (wrong id, port, source or question)", d);
                }
                if let Some(ip) = a {
                    crate::kprintln!("[net] DNS A {}.{}.{}.{} for {}", ip[0], ip[1], ip[2], ip[3], name);
                } else {
                    crate::kprintln!("[net] dns: no A record for {}", name);
                }
                return Some(a);
            }
            if end == 0 || crate::timer::cycles() >= end {
                break;
            }
            spins = spins.wrapping_add(1);
            if spins & 0xFF == 0 && net_abort() {
                pending.active = false;
                rx_demux_sync_active();
                return None;
            }
            core::hint::spin_loop();
        }
    }
    let d = pending.dropped;
    pending.active = false;
    rx_demux_sync_active();
    if d > 0 {
        crate::kprintln!("[net] dns: {} answers dropped (wrong id, port, source or question)", d);
    }
    None
}

#[cfg(feature = "pc")]
unsafe fn s3_dns_tcp_over_proxy_raw(name: &str, is_mx: bool, out: &mut [u8; 512]) -> Option<(usize, usize)> {
    use crate::dnscheck;
    let mut q = [0u8; 260];
    let qlen = if is_mx { dnscheck::question_mx(name, &mut q)? } else { dnscheck::question(name, &mut q)? };
    let id = crate::rng::next_u32() as u16;
    let mut msg = [0u8; dnscheck::QUERY_MAX];
    let mlen = dnscheck::query(id, &q[..qlen], &mut msg);
    let mut frame = [0u8; 2 + dnscheck::QUERY_MAX];
    frame[0] = (mlen >> 8) as u8;
    frame[1] = mlen as u8;
    frame[2..2 + mlen].copy_from_slice(&msg[..mlen]);

    let dns_ip = crate::afrivpn::tun_dns_ip();
    let cid = s3_dial_via_proxy(dns_ip, 53).ok()?;
    if s3_send_chunked(cid, &frame[..2 + mlen]).is_err() {
        s3_close(cid);
        return None;
    }
    let mut raw = [0u8; 514];
    let mut got = 0usize;
    let deadline = tcp_rto_deadline(3000);
    while got < raw.len() {
        rx_demux_pump();
        match s3_recv(cid, &mut raw[got..]) {
            Ok(0) => break,
            Ok(n) => {
                got += n;
                if got >= 2 {
                    let want = u16::from_be_bytes([raw[0], raw[1]]) as usize;
                    if want <= 512 && got >= 2 + want {
                        break;
                    }
                }
            }
            Err(ConnErr::Busy) => {
                if deadline == 0 || crate::timer::cycles() >= deadline || net_abort() {
                    break;
                }
                core::hint::spin_loop();
            }
            Err(_) => break,
        }
    }
    s3_close(cid);
    if got < 2 {
        return None;
    }
    let want = (u16::from_be_bytes([raw[0], raw[1]]) as usize).min(512);
    if got < 2 + want || want < 12 + qlen {
        return None;
    }
    let m = &raw[2..2 + want];
    let (rid, _) = crate::netparse::dns_header(m)?;
    let answer_bit = m[2] & 0x80 != 0;
    let qdcount = u16::from_be_bytes([m[4], m[5]]);
    let same_q = m[12..12 + qlen].iter().zip(&q[..qlen]).all(|(a, b)| a.to_ascii_lowercase() == b.to_ascii_lowercase());
    if rid != id || !answer_bit || qdcount != 1 || !same_q {
        return None;
    }
    out[..want].copy_from_slice(m);
    Some((want, qlen))
}

#[cfg(feature = "pc")]
pub fn s3_dns_resolve_routed(name: &str) -> Option<[u8; 4]> {
    // SAFETY: single-core kernel context.
    unsafe {
        if !net_present() && crate::nic::count() == 0 {
            return None;
        }
        if crate::afrivpn::stream_proxy_target().is_some() {
            let mut resp = [0u8; 512];
            let (n, _) = s3_dns_tcp_over_proxy_raw(name, false, &mut resp)?;
            return crate::netparse::dns_first_a(&resp[..n]);
        }
        if crate::afrivpn::noise_active() {
            let (ep_ip, _) = crate::afrivpn::endpoint();
            let (wan_ip, ep_mac) = s3_resolve_peer(ep_ip, false).ok()?;
            let tun_ip = crate::afrivpn::tun_ip_or(wan_ip);
            let tun_dns = crate::afrivpn::tun_dns_ip();
            let ep_if = afrilink_out_if_for(ep_ip);
            let id = crate::rng::next_u32() as u16;
            let port = crate::dnscheck::PORT_LO + (crate::rng::next_u32() % 16384) as u16;
            return s3_dns_ask_inner(ep_if, name, tun_ip, ep_mac, tun_dns, id, port).flatten();
        }
        if !DHCP_HAVE && !afrilink_enabled() {
            if crate::afrivpn::killswitch_on() {
                crate::afrivpn::note_leak_blocked();
                return None;
            }
            rx_reclaim();
            if !dhcp_stoppable() {
                return None;
            }
            RX_DEMUX_CUR = used_idx(addr_of!(NET_RX_USED.idx));
        }
        let out_if = afrilink_active_wan_if();
        let (our_ip, mask, gw, server) = afrilink_dns_cfg(out_if).unwrap_or((
            DHCP_IP,
            DHCP_MASK,
            DHCP_GW,
            read_volatile(addr_of!(DHCP_DNS)),
        ));
        if our_ip == [0; 4] {
            return None;
        }
        if crate::afrivpn::killswitch_blocks_egress(if server != [0; 4] { server } else { [1, 1, 1, 1] }, false, false) {
            return None;
        }
        let mut gw_mac_opt = None;
        if server != [0; 4] {
            let on_link = mask != [0; 4] && (0..4).all(|i| server[i] & mask[i] == our_ip[i] & mask[i]);
            let hop = if on_link { server } else { gw };
            let resolved = if let Some(m) = afrilink_resolve_mac(out_if, server) {
                Some(m)
            } else if hop != [0; 4] {
                s3_arp_resolve_on(out_if, &hop, &our_ip)
            } else {
                None
            };
            if let Some(mac) = resolved {
                if !on_link {
                    gw_mac_opt = Some(mac);
                }
                crate::kprintln!(
                    "[net] from {}.{}.{}.{}, {} {}.{}.{}.{} is at {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                    our_ip[0], our_ip[1], our_ip[2], our_ip[3],
                    if on_link { "name server" } else { "router" },
                    hop[0], hop[1], hop[2], hop[3],
                    mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
                );
                let id = crate::rng::next_u32() as u16;
                let port = crate::dnscheck::PORT_LO + (crate::rng::next_u32() % 16384) as u16;
                if let Some(res) = s3_dns_ask_inner(out_if, name, our_ip, mac, server, id, port) {
                    return res;
                }
            }
        }
        if net_abort() {
            return None;
        }
        let gw_mac = match gw_mac_opt {
            Some(m) => m,
            None => {
                if let Some(m) = afrilink_resolve_mac(out_if, [1, 1, 1, 1]) {
                    m
                } else if gw != [0; 4] {
                    s3_arp_resolve_on(out_if, &gw, &our_ip)?
                } else {
                    return None;
                }
            }
        };
        for fb in [[1u8, 1, 1, 1], [8u8, 8, 8, 8]] {
            if crate::afrivpn::killswitch_blocks_egress(fb, false, false) {
                continue;
            }
            if net_abort() {
                return None;
            }
            if fb == server {
                continue;
            }
            let fb_id = crate::rng::next_u32() as u16;
            let fb_port = crate::dnscheck::PORT_LO + (crate::rng::next_u32() % 16384) as u16;
            if let Some(res) = s3_dns_ask_inner(out_if, name, our_ip, gw_mac, fb, fb_id, fb_port) {
                return res;
            }
        }
        None
    }
}

#[cfg(feature = "pc")]
unsafe fn s3_dns_ask_mx_inner(
    out_if: usize,
    name: &str,
    our_ip: [u8; 4],
    mac: [u8; 6],
    server: [u8; 4],
    id: u16,
    port: u16,
) -> Option<Option<([u8; 253], usize)>> {
    use crate::dnscheck;
    let mut q = [0u8; 260];
    let qlen = dnscheck::question_mx(name, &mut q)?;
    let mut msg = [0u8; dnscheck::QUERY_MAX];
    let mlen = dnscheck::query(id, &q[..qlen], &mut msg);
    let mut fr = [0u8; 14 + 20 + 8 + dnscheck::QUERY_MAX];
    fr[..6].copy_from_slice(&mac);
    fr[6..12].copy_from_slice(&if_mac_of(out_if));
    fr[12] = 0x08;
    let total = 20 + 8 + mlen;
    fr[14] = 0x45;
    fr[16] = (total >> 8) as u8;
    fr[17] = total as u8;
    fr[22] = 64;
    fr[23] = 17;
    fr[26..30].copy_from_slice(&our_ip);
    fr[30..34].copy_from_slice(&server);
    let ipck = inet_checksum(&fr[14..34]);
    fr[24] = (ipck >> 8) as u8;
    fr[25] = ipck as u8;
    let ulen = 8 + mlen;
    fr[34] = (port >> 8) as u8;
    fr[35] = port as u8;
    fr[36] = 0;
    fr[37] = 53;
    fr[38] = (ulen >> 8) as u8;
    fr[39] = ulen as u8;
    fr[42..42 + mlen].copy_from_slice(&msg[..mlen]);
    let flen = 42 + mlen;
    let mut pseudo = [0u8; 12];
    pseudo[0..4].copy_from_slice(&our_ip);
    pseudo[4..8].copy_from_slice(&server);
    pseudo[9] = 17;
    pseudo[10] = (ulen >> 8) as u8;
    pseudo[11] = ulen as u8;
    let mut usum = inet_sum_add(0, &pseudo);
    usum = inet_sum_add(usum, &fr[34..flen]);
    let uck = match inet_sum_fold(usum) {
        0 => 0xFFFF,
        c => c,
    };
    fr[40] = (uck >> 8) as u8;
    fr[41] = uck as u8;

    let pending = &mut *addr_of_mut!(S3_DNS);
    pending.active = true;
    pending.is_mx = true;
    pending.server = server;
    pending.port = port;
    pending.id = id;
    pending.q[..qlen].copy_from_slice(&q[..qlen]);
    pending.qlen = qlen;
    pending.answer = None;
    pending.mx_done = false;
    pending.mx_ok = false;
    pending.mx_len = 0;
    pending.dropped = 0;
    rx_demux_sync_active();

    for _ in 0..2 {
        if crate::afrivpn::noise_should_encap(server)
            || (crate::afrivpn::noise_active() && server == crate::afrivpn::tun_dns_ip())
        {
            if let Some(enc) = crate::afrivpn::encap_ip_packet(&fr[14..flen]) {
                let (ep_ip, ep_port) = crate::afrivpn::endpoint();
                let lport = crate::afrivpn::local_udp_port();
                let ep_if = afrilink_out_if_for(ep_ip);
                let wan_ip = afrilink_route_cfg(ep_if).map_or(DHCP_IP, |t| t.0);
                let wan_mac = if_mac_of(ep_if);
                let _ = vpn_tx_outer_udp(ep_if, &wan_mac, wan_ip, &mac, ep_ip, lport, ep_port, &enc);
            }
        } else {
            tx_via_sqm_or_raw(out_if, &fr[..flen]);
        }
        let end = tcp_rto_deadline(2000);
        let mut spins = 0u32;
        loop {
            rx_demux_pump();
            if pending.mx_done {
                let res = if pending.mx_ok { Some((pending.mx_host, pending.mx_len)) } else { None };
                pending.active = false;
                pending.is_mx = false;
                rx_demux_sync_active();
                return Some(res);
            }
            if end == 0 || crate::timer::cycles() >= end {
                break;
            }
            spins = spins.wrapping_add(1);
            if spins & 0xFF == 0 && net_abort() {
                pending.active = false;
                pending.is_mx = false;
                rx_demux_sync_active();
                return None;
            }
            core::hint::spin_loop();
        }
    }
    pending.active = false;
    pending.is_mx = false;
    rx_demux_sync_active();
    None
}

#[cfg(feature = "pc")]
pub fn s3_dns_resolve_mx_routed(name: &str) -> Option<([u8; 253], usize)> {
    // SAFETY: single-core kernel context.
    unsafe {
        if !net_present() && crate::nic::count() == 0 {
            return None;
        }
        if crate::afrivpn::stream_proxy_target().is_some() {
            let mut resp = [0u8; 512];
            let (n, _) = s3_dns_tcp_over_proxy_raw(name, true, &mut resp)?;
            return crate::dnscheck::dns_lowest_mx(&resp[..n]);
        }
        if crate::afrivpn::noise_active() {
            let (ep_ip, _) = crate::afrivpn::endpoint();
            let (wan_ip, ep_mac) = s3_resolve_peer(ep_ip, false).ok()?;
            let tun_ip = crate::afrivpn::tun_ip_or(wan_ip);
            let tun_dns = crate::afrivpn::tun_dns_ip();
            let ep_if = afrilink_out_if_for(ep_ip);
            let id = crate::rng::next_u32() as u16;
            let port = crate::dnscheck::PORT_LO + (crate::rng::next_u32() % 16384) as u16;
            return s3_dns_ask_mx_inner(ep_if, name, tun_ip, ep_mac, tun_dns, id, port).flatten();
        }
        if !DHCP_HAVE && !afrilink_enabled() {
            if crate::afrivpn::killswitch_on() {
                crate::afrivpn::note_leak_blocked();
                return None;
            }
            rx_reclaim();
            if !dhcp_stoppable() {
                return None;
            }
            RX_DEMUX_CUR = used_idx(addr_of!(NET_RX_USED.idx));
        }
        let out_if = afrilink_active_wan_if();
        let (our_ip, mask, gw, server) = afrilink_dns_cfg(out_if).unwrap_or((
            DHCP_IP,
            DHCP_MASK,
            DHCP_GW,
            read_volatile(addr_of!(DHCP_DNS)),
        ));
        if our_ip == [0; 4] || server == [0; 4] {
            return None;
        }
        if crate::afrivpn::killswitch_blocks_egress(server, false, false) {
            return None;
        }
        let on_link = mask != [0; 4] && (0..4).all(|i| server[i] & mask[i] == our_ip[i] & mask[i]);
        let hop = if on_link { server } else { gw };
        let mac = if let Some(m) = afrilink_resolve_mac(out_if, server) {
            m
        } else if hop != [0; 4] {
            s3_arp_resolve_on(out_if, &hop, &our_ip)?
        } else {
            return None;
        };
        let id = crate::rng::next_u32() as u16;
        let port = crate::dnscheck::PORT_LO + (crate::rng::next_u32() % 16384) as u16;
        s3_dns_ask_mx_inner(out_if, name, our_ip, mac, server, id, port).flatten()
    }
}

// ---------------------------------------------------------------------------
// `afrinet` Shell Diagnostics, Routing Controls, & Scale Verification Commands
// ---------------------------------------------------------------------------

#[cfg(feature = "pc")]
pub fn afrinet_status() {
    let n = crate::nic::count();
    crate::kprintln!(
        "[afrinet] nics={} s3_open={} rx_demux_armed={} passes={}",
        n,
        s3_open_count(),
        unsafe { RX_DEMUX_ARMED },
        unsafe { RX_DEMUX_PASSES }
    );
    for i in 0..n {
        if let Some(s) = crate::nic::slot(i) {
            let ip = unsafe { afrilink_if_ip(i) }.unwrap_or_else(|| if i == 0 { unsafe { srv_our_ip() } } else { s.ip });
            crate::kprintln!(
                "  eth{}: {} unit={} zone={} ip={}.{}.{}.{} MAC={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} link={} rx={} tx={}",
                i,
                crate::nic::short_of(i),
                s.unit,
                s.zone.name(),
                ip[0], ip[1], ip[2], ip[3],
                s.mac[0], s.mac[1], s.mac[2], s.mac[3], s.mac[4], s.mac[5],
                if crate::nic::link_up_on(i) { "up" } else { "down" },
                s.rx_frames,
                s.tx_frames
            );
        }
    }
    let (avail, used, recycled) = net_rx_ring_snapshot();
    crate::kprintln!("[net] rx availidx {} usedidx {} recycled {}", avail, used, recycled);
    afriwall_status();
    afrisqm_status();
}

#[cfg(feature = "pc")]
pub fn afrinet_set_zone(args: &str) {
    let mut w = args.split_whitespace();
    let (Some(iface), Some(z)) = (w.next(), w.next()) else {
        crate::kprintln!("usage: afrinet zone <ethN> wan|lan|dmz");
        return;
    };
    let Some(idx) = iface.strip_prefix("eth").and_then(|s| s.parse::<usize>().ok()) else {
        crate::kprintln!("[afrinet] bad interface '{}'", iface);
        return;
    };
    let zone = match z {
        "wan" => crate::nic::NicZone::Wan,
        "lan" => crate::nic::NicZone::Lan,
        "dmz" => crate::nic::NicZone::Dmz,
        _ => {
            crate::kprintln!("[afrinet] zone must be wan, lan, or dmz");
            return;
        }
    };
    if crate::nic::set_zone(idx, zone) {
        // SAFETY: single-core kernel context.
        unsafe {
            if let Some(ref mut fw) = *addr_of_mut!(AFRIWALL) {
                if let Some(w_if) = crate::nic::find_by_zone(crate::nic::NicZone::Wan) {
                    fw.wan_if = w_if as u8;
                }
                if let Some(l_if) = crate::nic::find_by_zone(crate::nic::NicZone::Lan) {
                    fw.lan_if = l_if as u8;
                    if let Some(sl) = crate::nic::slot(l_if) {
                        if sl.ip != [0; 4] && sl.mask != [0; 4] {
                            fw.lan_gw_ip = sl.ip;
                            fw.lan_mask = sl.mask;
                            fw.lan_net = [
                                sl.ip[0] & sl.mask[0],
                                sl.ip[1] & sl.mask[1],
                                sl.ip[2] & sl.mask[2],
                                sl.ip[3] & sl.mask[3],
                            ];
                        }
                    }
                }
            }
        }
        crate::kprintln!("[afrinet] eth{} zone={}", idx, zone.name());
    } else {
        crate::kprintln!("[afrinet] no such interface eth{}", idx);
    }
}

#[cfg(feature = "pc")]
pub fn afrinet_set_ip(args: &str) {
    let mut w = args.split_whitespace();
    let (Some(iface), Some(ip_s), Some(mask_s)) = (w.next(), w.next(), w.next()) else {
        crate::kprintln!("usage: afrinet ip <ethN> <ip> <mask> [gw]");
        return;
    };
    let Some(idx) = iface.strip_prefix("eth").and_then(|s| s.parse::<usize>().ok()) else {
        crate::kprintln!("[afrinet] bad interface '{}'", iface);
        return;
    };
    let (Some(ip), Some(mask)) = (afriwall_parse_ip(ip_s), afriwall_parse_ip(mask_s)) else {
        crate::kprintln!("[afrinet] invalid IP or mask");
        return;
    };
    let gw = w.next().and_then(afriwall_parse_ip);
    if !crate::nic::set_ip(idx, ip, mask) {
        crate::kprintln!("[afrinet] no such interface eth{}", idx);
        return;
    }
    // SAFETY: single-core kernel context.
    unsafe {
        if idx == 0 {
            DHCP_IP = ip;
            DHCP_MASK = mask;
            if let Some(g) = gw {
                DHCP_GW = g;
            }
            DHCP_HAVE = true;
        }
        if let Some(ref mut fw) = *addr_of_mut!(AFRIWALL) {
            if crate::nic::slot(idx).is_some_and(|s| s.zone == crate::nic::NicZone::Wan) {
                fw.wan_ip = ip;
            } else if crate::nic::slot(idx).is_some_and(|s| s.zone == crate::nic::NicZone::Lan) {
                fw.lan_gw_ip = ip;
                fw.lan_mask = mask;
                fw.lan_net = [ip[0] & mask[0], ip[1] & mask[1], ip[2] & mask[2], ip[3] & mask[3]];
            }
        }
    }
    crate::kprintln!("[afrinet] eth{} ip={}.{}.{}.{} mask={}.{}.{}.{}", idx, ip[0], ip[1], ip[2], ip[3], mask[0], mask[1], mask[2], mask[3]);
}

#[cfg(feature = "pc")]
pub fn afrinet_forward(on: bool) {
    FORWARD_ACTIVE.store(on, core::sync::atomic::Ordering::Release);
    // SAFETY: single-core kernel context.
    unsafe {
        rx_demux_sync_active();
        if on && DHCP_HAVE && DHCP_GW != [0; 4] && arp_cache_get(&DHCP_GW).is_none() && net_present() {
            let f = arp_frame(1, &DHCP_IP, &[0; 6], &DHCP_GW);
            tx_frame_raw_on(0, &f);
        }
    }
    crate::kprintln!("[afrinet] forward={}", if on { "on" } else { "off" });
}

#[cfg(feature = "pc")]
pub fn afrinet_pump_ms(ms: u64) {
    let clamped = ms.clamp(10, 30_000);
    FORWARD_ACTIVE.store(true, core::sync::atomic::Ordering::Release);
    // SAFETY: single-core kernel context.
    unsafe { rx_demux_sync_active() };
    let until = crate::timer::deadline_us(clamped * 1000);
    let mut abort = false;
    while !crate::timer::past(until) && !abort {
        rx_demux_pump();
        while let Some(c) = crate::uart::getc() {
            if c == 3 {
                abort = true;
                break;
            }
        }
        core::hint::spin_loop();
    }
    crate::kprintln!("[afrinet] pump {}ms done", clamped);
}

#[cfg(feature = "pc")]
pub fn afrinet_concurrent_demux_test(args: &str) -> bool {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        crate::kprintln!("[afrinet] demuxtest refused: requires fw_cfg opt/afrisovera/test-grants");
        return false;
    }
    let mut w = args.split_whitespace();
    let (Some(ip_s), Some(port_s)) = (w.next(), w.next()) else {
        crate::kprintln!("usage: afrinet demuxtest <peer_ip> <port> [count]");
        return false;
    };
    let Some(peer_ip) = afriwall_parse_ip(ip_s) else {
        crate::kprintln!("[afrinet] bad peer IP");
        return false;
    };
    let Ok(peer_port) = port_s.parse::<u16>() else {
        crate::kprintln!("[afrinet] bad port");
        return false;
    };
    let count = w.next().and_then(|s| s.parse::<usize>().ok()).unwrap_or(4).clamp(1, 16);

    let frames0 = crate::frame::used_frames();
    let mut ids = [0u32; 16];
    let mut dialed = 0usize;
    for slot in ids.iter_mut().take(count) {
        match s3_dial_start(peer_ip, peer_port, false) {
            Ok(id) => {
                *slot = id;
                dialed += 1;
            }
            Err(_) => break,
        }
    }
    let mut established = [false; 16];
    let mut sent = [false; 16];
    let mut done = [false; 16];
    let mut rx_ok = 0usize;
    let deadline = crate::timer::deadline_us(15_000_000);
    while !crate::timer::past(deadline) && done[..dialed].iter().any(|&d| !d) {
        for i in 0..dialed {
            if done[i] {
                continue;
            }
            if !established[i] {
                match s3_dial_poll(ids[i]) {
                    Some(Ok(())) => established[i] = true,
                    Some(Err(_)) => done[i] = true,
                    None => {}
                }
            }
            if established[i] && !sent[i] {
                let msg = b"GET /demux HTTP/1.0\r\n\r\n";
                if s3_send(ids[i], msg).is_ok() {
                    sent[i] = true;
                } else {
                    done[i] = true;
                }
            }
            if sent[i] && !done[i] {
                let mut rbuf = [0u8; 256];
                match s3_try_recv(ids[i], &mut rbuf) {
                    Ok(Some(n)) if n > 0 => {
                        if rbuf[..n].windows(6).any(|win| win == b"200 OK") {
                            rx_ok += 1;
                        }
                        s3_close(ids[i]);
                        done[i] = true;
                    }
                    Ok(Some(_)) | Err(_) => {
                        s3_close(ids[i]);
                        done[i] = true;
                    }
                    Ok(None) => {}
                }
            }
        }
        core::hint::spin_loop();
    }
    for i in 0..dialed {
        if !done[i] && s3_is_open(ids[i]) {
            s3_reset(ids[i], "demuxtest timeout");
        }
    }
    let (avail, used, recycled) = net_rx_ring_snapshot();
    let ring_ok = net_rx_ring_ok();
    let frames1 = crate::frame::used_frames();
    let pass = dialed == count && rx_ok == count && s3_open_count() == 0 && ring_ok && frames0 == frames1;
    crate::kprintln!(
        "[afrinet] demuxtest: {} (dialed={}/{} rx_ok={} open={} ring_ok={} avail={} used={} rec={} frames={}->{})",
        if pass { "PASS" } else { "FAIL" },
        dialed,
        count,
        rx_ok,
        s3_open_count(),
        ring_ok,
        avail,
        used,
        recycled,
        frames0,
        frames1
    );
    pass
}

#[cfg(feature = "pc")]
pub fn afrinet_selftest() -> bool {
    let r_ok = crate::rtl8169::selftest();
    let s_ok = afrisqm_saturation_test();
    let mut slots_ok = crate::nic::count() <= crate::nic::MAX_NICS;
    if crate::nic::count() > 0 {
        slots_ok &= crate::nic::slot(0).is_some();
    }
    let pass = r_ok && s_ok && slots_ok && s3_open_count() == 0;
    crate::kprintln!("[afrinet] selftest: {}", if pass { "PASS" } else { "FAIL" });
    pass
}

// ---------------------------------------------------------------------------
// AfriLink SC-11a: Multi-WAN < 2 s Failover, Starlink LEO Satellite Profile,
// PPPoE (RFC 2516 + MSS=1452 clamp), & USB CDC-MBIM Runtime Integration.
// ---------------------------------------------------------------------------

#[cfg(feature = "pc")]
struct AfriLinkIo {
    decap_buf: alloc::vec::Vec<u8>,
    rx_txq: alloc::vec::Vec<([u8; 1600], usize, usize)>,
    tick_txq: alloc::vec::Vec<([u8; 1600], usize, usize)>,
}

#[cfg(feature = "pc")]
impl AfriLinkIo {
    fn new_boxed() -> alloc::boxed::Box<Self> {
        let mut rx_txq = alloc::vec::Vec::with_capacity(4);
        rx_txq.resize(4, ([0u8; 1600], 0, 0));
        let mut tick_txq = alloc::vec::Vec::with_capacity(8);
        tick_txq.resize(8, ([0u8; 1600], 0, 0));
        alloc::boxed::Box::new(Self {
            decap_buf: alloc::vec![0u8; 1600],
            rx_txq,
            tick_txq,
        })
    }
}

#[cfg(feature = "pc")]
static mut AFRILINK: Option<alloc::boxed::Box<crate::afrilink::AfriLinkManager>> = None;
#[cfg(feature = "pc")]
static mut AFRILINK_IO: Option<alloc::boxed::Box<AfriLinkIo>> = None;
#[cfg(feature = "pc")]
static mut AFRILINK_TX_BUF: Option<alloc::boxed::Box<[u8; 1536]>> = None;

#[cfg(feature = "pc")]
fn afrilink_now_ms() -> u64 {
    crate::timer::monotonic_ns() / 1_000_000
}

#[cfg(feature = "pc")]
unsafe fn afrilink_or_init() -> Option<&'static mut crate::afrilink::AfriLinkManager> {
    if (*addr_of!(AFRILINK_IO)).is_none() {
        *addr_of_mut!(AFRILINK_IO) = Some(AfriLinkIo::new_boxed());
    }
    if (*addr_of!(AFRILINK_TX_BUF)).is_none() {
        *addr_of_mut!(AFRILINK_TX_BUF) = Some(alloc::boxed::Box::new([0u8; 1536]));
    }
    if (*addr_of!(AFRILINK)).is_none() {
        *addr_of_mut!(AFRILINK) = Some(alloc::boxed::Box::new(crate::afrilink::AfriLinkManager::new()));
    }
    (*addr_of_mut!(AFRILINK)).as_deref_mut()
}

#[cfg(feature = "pc")]
pub fn afrilink_enabled() -> bool {
    // SAFETY: single-core kernel context.
    unsafe { (*addr_of!(AFRILINK)).as_ref().is_some_and(|m| m.enabled) }
}

#[cfg(feature = "pc")]
unsafe fn afrilink_active_wan_if() -> usize {
    if let Some(mgr) = (*addr_of!(AFRILINK)).as_ref() {
        if mgr.enabled {
            if let Some(idx) = mgr.active_wan {
                return idx;
            }
        }
    }
    0
}

#[cfg(feature = "pc")]
unsafe fn afrilink_out_if_for(dst_ip: [u8; 4]) -> usize {
    if let Some(mgr) = (*addr_of!(AFRILINK)).as_ref() {
        if mgr.enabled {
            if dst_ip == crate::afrilink::STARLINK_DISH_IP {
                if let Some((dif, ..)) = mgr.starlink_dish_route() {
                    return dif;
                }
            }
            if let Some(idx) = mgr.active_wan {
                return idx;
            }
        }
    }
    0
}

#[cfg(feature = "pc")]
unsafe fn if_mac_of(if_idx: usize) -> [u8; 6] {
    let m = crate::nic::mac_of(if_idx);
    if m != [0; 6] {
        m
    } else if if_idx == 0 {
        read_volatile(addr_of!(NET_MAC))
    } else {
        [0; 6]
    }
}

#[cfg(feature = "pc")]
unsafe fn afrilink_route_cfg(if_idx: usize) -> Option<([u8; 4], [u8; 4], [u8; 4])> {
    let mgr = (*addr_of!(AFRILINK)).as_ref()?;
    if !mgr.enabled || if_idx >= crate::afrilink::MAX_WANS {
        return None;
    }
    let w = &mgr.wans[if_idx];
    if !w.configured || w.ip == [0; 4] {
        return None;
    }
    Some((w.ip, w.mask, w.gw))
}

#[cfg(feature = "pc")]
unsafe fn afrilink_dns_cfg(if_idx: usize) -> Option<([u8; 4], [u8; 4], [u8; 4], [u8; 4])> {
    let mgr = (*addr_of!(AFRILINK)).as_ref()?;
    if !mgr.enabled || if_idx >= crate::afrilink::MAX_WANS {
        return None;
    }
    let w = &mgr.wans[if_idx];
    if !w.configured || w.ip == [0; 4] {
        return None;
    }
    Some((w.ip, w.mask, w.gw, w.dns))
}

#[cfg(feature = "pc")]
unsafe fn afrilink_is_pppoe(if_idx: usize) -> bool {
    let Some(mgr) = (*addr_of!(AFRILINK)).as_ref() else { return false };
    mgr.enabled && if_idx < crate::afrilink::MAX_WANS && mgr.wans[if_idx].configured && mgr.wans[if_idx].profile == crate::afrilink::WanProfile::Pppoe
}

#[cfg(feature = "pc")]
unsafe fn afrilink_active_wan_ip() -> Option<[u8; 4]> {
    let mgr = (*addr_of!(AFRILINK)).as_ref()?;
    if !mgr.enabled {
        return None;
    }
    let idx = mgr.active_wan?;
    let w = &mgr.wans[idx];
    (w.ip != [0; 4]).then_some(w.ip)
}

#[cfg(feature = "pc")]
unsafe fn afrilink_if_ip(if_idx: usize) -> Option<[u8; 4]> {
    let mgr = (*addr_of!(AFRILINK)).as_ref()?;
    if !mgr.enabled || if_idx >= crate::afrilink::MAX_WANS {
        return None;
    }
    let w = &mgr.wans[if_idx];
    (w.configured && w.ip != [0; 4]).then_some(w.ip)
}

#[cfg(feature = "pc")]
unsafe fn afrilink_pppoe_wrap(if_idx: usize, frame: &[u8], out: &mut [u8]) -> Option<usize> {
    let mgr = (*addr_of_mut!(AFRILINK)).as_deref_mut()?;
    if !mgr.enabled || if_idx >= crate::afrilink::MAX_WANS || frame.len() < 14 {
        return None;
    }
    let w = &mut mgr.wans[if_idx];
    if w.profile != crate::afrilink::WanProfile::Pppoe
        || w.pppoe.phase != crate::afrilink::PppoePhase::Established
        || w.pppoe.session_id == 0
    {
        return None;
    }
    let etype = u16::from_be_bytes([frame[12], frame[13]]);
    if etype != crate::pppoe_proto::ETH_TYPE_IPV4 && etype != crate::pppoe_proto::ETH_TYPE_IPV6 {
        return None;
    }
    let smac = crate::nic::mac_of(if_idx);
    let dmac = if w.pppoe.ac_mac != [0; 6] { w.pppoe.ac_mac } else { [frame[0], frame[1], frame[2], frame[3], frame[4], frame[5]] };
    match crate::pppoe_proto::encapsulate_ip_frame(frame, dmac, smac, w.pppoe.session_id, out) {
        Ok(plen) => {
            w.pppoe.mss_clamped_tx += 1;
            Some(plen)
        }
        Err(_) => None,
    }
}

#[cfg(feature = "pc")]
unsafe fn afrilink_resolve_mac(out_if: usize, dst_ip: [u8; 4]) -> Option<[u8; 6]> {
    let mgr = (*addr_of!(AFRILINK)).as_ref()?;
    if !mgr.enabled || out_if >= crate::afrilink::MAX_WANS {
        return None;
    }
    let w = &mgr.wans[out_if];
    if !w.configured {
        return None;
    }
    if dst_ip == crate::afrilink::STARLINK_DISH_IP && w.profile == crate::afrilink::WanProfile::Starlink {
        if w.dish_known && w.dish_mac != [0; 6] {
            return Some(w.dish_mac);
        }
        if let Some(m) = arp_cache_get(&dst_ip) {
            return Some(m);
        }
        if let Some((m, _)) = lan_arp_get(&dst_ip) {
            return Some(m);
        }
    }
    if w.profile == crate::afrilink::WanProfile::Pppoe && w.pppoe.ac_mac != [0; 6] {
        return Some(w.pppoe.ac_mac);
    }
    let on_link = w.mask != [0; 4] && (0..4).all(|k| (dst_ip[k] & w.mask[k]) == (w.ip[k] & w.mask[k]));
    if on_link {
        if let Some(m) = arp_cache_get(&dst_ip) {
            return Some(m);
        }
        if let Some((m, _)) = lan_arp_get(&dst_ip) {
            return Some(m);
        }
    } else if w.gw_known && w.gw_mac != [0; 6] {
        return Some(w.gw_mac);
    }
    None
}

#[cfg(feature = "pc")]
unsafe fn afrilink_sync_afriwall(flush_snat: bool) {
    let Some(mgr) = (*addr_of!(AFRILINK)).as_ref() else { return };
    let dish = mgr.starlink_dish_route().map(|(dif, dip, _, _)| (dif as u8, dip));
    let active = mgr.active_wan;
    if let Some(ref mut fw) = *addr_of_mut!(AFRIWALL) {
        fw.dish_route = dish;
        if let Some(wan_if) = active {
            let wip = mgr.wans[wan_if].ip;
            let changed = fw.wan_if != wan_if as u8 || (wip != [0; 4] && fw.wan_ip != wip);
            fw.wan_if = wan_if as u8;
            if wip != [0; 4] {
                fw.wan_ip = wip;
                DHCP_IP = wip;
                DHCP_MASK = mgr.wans[wan_if].mask;
                DHCP_GW = mgr.wans[wan_if].gw;
                DHCP_DNS = mgr.wans[wan_if].dns;
                DHCP_HAVE = true;
                afriwall_sync_services(fw, &*addr_of!(SRV_ENG), wip);
            }
            if flush_snat && changed {
                fw.clear_snat_on_failover(Some(crate::afrilink::STARLINK_DISH_IP));
            }
        }
    } else if let Some(wan_if) = active {
        let wip = mgr.wans[wan_if].ip;
        if wip != [0; 4] {
            DHCP_IP = wip;
            DHCP_MASK = mgr.wans[wan_if].mask;
            DHCP_GW = mgr.wans[wan_if].gw;
            DHCP_DNS = mgr.wans[wan_if].dns;
            DHCP_HAVE = true;
        }
    }
}

#[cfg(feature = "pc")]
unsafe fn afrilink_apply_events(evs: &crate::afrilink::StepEvents) {
    for item in evs.as_slice().iter().flatten() {
        match *item {
            crate::afrilink::RouteEvent::ActiveSet { if_idx } => {
                let p = (*addr_of!(AFRILINK)).as_ref().map_or("-", |m| m.wans[if_idx].profile.name());
                afrilink_sync_afriwall(true);
                crate::kprintln!("[afrilink] active WAN: eth{} ({})", if_idx, p);
            }
            crate::afrilink::RouteEvent::Failover { from_if, to_if, latency_ms } => {
                let (ip, p, cgnat) = (*addr_of!(AFRILINK))
                    .as_ref()
                    .map_or(([0; 4], "-", false), |m| (m.wans[to_if].ip, m.wans[to_if].profile.name(), m.wans[to_if].cgnat_detected));
                afrilink_sync_afriwall(true);
                crate::kprintln!(
                    "[afrilink] failover: eth{} -> eth{} ({} ms, profile={}, wan {}.{}.{}.{}, cgnat={})",
                    from_if, to_if, latency_ms, p, ip[0], ip[1], ip[2], ip[3], cgnat
                );
            }
            crate::afrilink::RouteEvent::Failback { from_if, to_if, latency_ms } => {
                let (ip, p) = (*addr_of!(AFRILINK))
                    .as_ref()
                    .map_or(([0; 4], "-"), |m| (m.wans[to_if].ip, m.wans[to_if].profile.name()));
                afrilink_sync_afriwall(true);
                crate::kprintln!(
                    "[afrilink] failback: eth{} -> eth{} ({} ms, profile={}, wan {}.{}.{}.{})",
                    from_if, to_if, latency_ms, p, ip[0], ip[1], ip[2], ip[3]
                );
            }
            crate::afrilink::RouteEvent::LeaseUpdated { if_idx, ip, mask, gw, dns, lease_s, cgnat } => {
                let _ = crate::nic::set_ip(if_idx, ip, mask);
                if let Some(s) = crate::nic::slot(if_idx) {
                    if s.kind == crate::nic::DriverKind::Usb && crate::xhci::net_mbim_on(s.unit as usize) {
                        crate::xhci::mbim_set_local_ip(s.unit as usize, ip);
                    }
                }
                let transitions = (*addr_of!(AFRILINK)).as_ref().map_or(0, |m| m.wans[if_idx].dhcp_transitions);
                let is_starlink = (*addr_of!(AFRILINK)).as_ref().is_some_and(|m| m.wans[if_idx].profile == crate::afrilink::WanProfile::Starlink);
                afrilink_sync_afriwall(false);
                crate::kprintln!(
                    "[afrilink] eth{} lease: {}.{}.{}.{} gw={}.{}.{}.{} dns={}.{}.{}.{} lease={}s cgnat={} transitions={} dish_route={}",
                    if_idx, ip[0], ip[1], ip[2], ip[3], gw[0], gw[1], gw[2], gw[3], dns[0], dns[1], dns[2], dns[3],
                    lease_s, cgnat, transitions, is_starlink
                );
            }
            crate::afrilink::RouteEvent::Dhcpv6PdUpdated { if_idx, prefix_len } => {
                crate::kprintln!("[afrilink] eth{} dhcpv6-pd: /{} delegated", if_idx, prefix_len);
            }
            crate::afrilink::RouteEvent::HandoverEnter { if_idx } => {
                let grace = (*addr_of!(AFRILINK)).as_ref().map_or(18_000, |m| m.wans[if_idx].handover_grace_ms);
                crate::kprintln!("[afrilink] eth{} starlink: State::Handover entered ({}ms LEO grace)", if_idx, grace);
            }
            crate::afrilink::RouteEvent::HandoverRecover { if_idx } => {
                let surv = (*addr_of!(AFRILINK)).as_ref().map_or(0, |m| m.wans[if_idx].handovers_survived);
                crate::kprintln!("[afrilink] eth{} starlink: State::Handover recovered (survived={})", if_idx, surv);
            }
            crate::afrilink::RouteEvent::HandoverTimeout { if_idx } => {
                crate::kprintln!("[afrilink] eth{} starlink: State::Handover grace expired -> Degraded", if_idx);
            }
            crate::afrilink::RouteEvent::PppoeEstablished { if_idx, session_id, ip, dns } => {
                let _ = crate::nic::set_ip(if_idx, ip, [255, 255, 255, 255]);
                let _ = crate::nic::set_mtu(if_idx, crate::pppoe_proto::PPPOE_MRU);
                afrilink_sync_afriwall(false);
                crate::kprintln!(
                    "[afrilink] eth{} pppoe: session={:#06x} mru=1492 mss=1452 ip={}.{}.{}.{} dns={}.{}.{}.{}",
                    if_idx, session_id, ip[0], ip[1], ip[2], ip[3], dns[0], dns[1], dns[2], dns[3]
                );
            }
        }
    }
}

#[cfg(feature = "pc")]
#[inline(never)]
unsafe fn afrilink_on_rx(in_if: usize, fr: &[u8]) -> (bool, Option<usize>) {
    let Some(mgr) = (*addr_of_mut!(AFRILINK)).as_deref_mut() else {
        return (false, None);
    };
    let Some(io) = (*addr_of_mut!(AFRILINK_IO)).as_deref_mut() else {
        return (false, None);
    };
    if !mgr.enabled || in_if >= crate::afrilink::MAX_WANS || !mgr.wans[in_if].configured {
        return (false, None);
    }
    let now_ms = afrilink_now_ms();
    let mac = crate::nic::mac_of(in_if);
    let mut tx_n = 0usize;
    let rx_txq = &mut io.rx_txq;
    let (consumed, dlen, evs) = mgr.on_rx_frame(in_if, mac, fr, now_ms, &mut io.decap_buf, &mut |out_if, pkt| {
        if tx_n < rx_txq.len() && pkt.len() <= 1600 {
            rx_txq[tx_n].0[..pkt.len()].copy_from_slice(pkt);
            rx_txq[tx_n].1 = pkt.len();
            rx_txq[tx_n].2 = out_if;
            tx_n += 1;
        }
    });
    for i in 0..tx_n {
        let qlen = rx_txq[i].1;
        tx_raw_on_hw(rx_txq[i].2, &rx_txq[i].0[..qlen]);
        crate::drbg::wipe(&mut rx_txq[i].0[..qlen]);
        rx_txq[i].1 = 0;
    }
    afrilink_apply_events(&evs);
    (consumed, dlen)
}

#[cfg(feature = "pc")]
#[inline(never)]
unsafe fn afrilink_tick() {
    let Some(mgr) = (*addr_of_mut!(AFRILINK)).as_deref_mut() else {
        return;
    };
    let Some(io) = (*addr_of_mut!(AFRILINK_IO)).as_deref_mut() else {
        return;
    };
    if !mgr.enabled {
        return;
    }
    let now_ms = afrilink_now_ms();
    let mut macs = [[0u8; 6]; crate::afrilink::MAX_WANS];
    let mut carriers = [false; crate::afrilink::MAX_WANS];
    for i in 0..crate::afrilink::MAX_WANS {
        if mgr.wans[i].configured {
            macs[i] = crate::nic::mac_of(i);
            carriers[i] = crate::nic::link_up_on(i);
        }
    }
    let mut tx_n = 0usize;
    let tick_txq = &mut io.tick_txq;
    let evs = mgr.step_tick(now_ms, &macs, &carriers, &mut |out_if, pkt| {
        if tx_n < tick_txq.len() && pkt.len() <= 1600 {
            tick_txq[tx_n].0[..pkt.len()].copy_from_slice(pkt);
            tick_txq[tx_n].1 = pkt.len();
            tick_txq[tx_n].2 = out_if;
            tx_n += 1;
        }
    });
    for i in 0..tx_n {
        tx_raw_on_hw(tick_txq[i].2, &tick_txq[i].0[..tick_txq[i].1]);
    }
    afrilink_apply_events(&evs);
}

#[cfg(feature = "pc")]
fn parse_eth_idx(s: &str) -> Option<usize> {
    s.strip_prefix("eth").and_then(|n| n.parse::<usize>().ok()).filter(|&i| i < crate::afrilink::MAX_WANS)
}

#[cfg(feature = "pc")]
pub fn afrilink_status() {
    // SAFETY: single-core kernel context.
    unsafe {
        let Some(mgr) = (*addr_of!(AFRILINK)).as_ref() else {
            crate::kprintln!("[afrilink] status: disabled (0 B allocated)");
            return;
        };
        let act = mgr.active_wan.map_or(-1isize, |i| i as isize);
        crate::kprintln!(
            "[afrilink] status: enabled={} active_wan={} failovers={} failbacks={} last_failover_ms={} failback_hold_ms={}",
            mgr.enabled, act, mgr.failover_count, mgr.failback_count, mgr.last_failover_latency_ms, mgr.failback_hold_ms
        );
        for w in &mgr.wans {
            if !w.configured {
                continue;
            }
            crate::kprintln!(
                "  eth{}: role={} profile={} state={} ip={}.{}.{}.{} gw={}.{}.{}.{} mtu={} cgnat={} lease={}s trans={} dish_route={} v6pd=/{} pppoe={} sess={:#06x} mss_tx={} wiped={} probes={}/{} handovers={}",
                w.if_idx,
                w.role.name(),
                w.profile.name(),
                w.state.name(),
                w.ip[0], w.ip[1], w.ip[2], w.ip[3],
                w.gw[0], w.gw[1], w.gw[2], w.gw[3],
                w.mtu,
                w.cgnat_detected,
                w.dhcp_lease_s,
                w.dhcp_transitions,
                w.dish_route_active,
                w.ipv6_pd_len,
                w.pppoe.phase.name(),
                w.pppoe.session_id,
                w.pppoe.mss_clamped_tx,
                w.pppoe.creds_wiped,
                w.probes_rx,
                w.probes_tx,
                w.handovers_survived
            );
        }
    }
}

#[cfg(feature = "pc")]
pub fn afrilink_cmd(args: &str) {
    let trimmed = args.trim();
    let (sub, rest) = trimmed.split_once(' ').unwrap_or((trimmed, ""));
    let rest = rest.trim();
    match sub {
        "" | "status" => afrilink_status(),
        "enable" => {
            // SAFETY: single-core kernel context.
            unsafe {
                if let Some(m) = afrilink_or_init() {
                    m.enabled = true;
                    rx_demux_sync_active();
                    crate::kprintln!("[afrilink] enabled");
                }
            }
        }
        "disable" => {
            // SAFETY: single-core kernel context.
            unsafe {
                if let Some(ref mut m) = *addr_of_mut!(AFRILINK) {
                    m.wipe_all_secrets();
                    m.enabled = false;
                }
                *addr_of_mut!(AFRILINK) = None;
                *addr_of_mut!(AFRILINK_IO) = None;
                *addr_of_mut!(AFRILINK_TX_BUF) = None;
                rx_demux_sync_active();
            }
            crate::kprintln!("[afrilink] disabled (secrets wiped)");
        }
        "profile" => {
            let mut w = rest.split_whitespace();
            let (Some(ifs), Some(rs), Some(ps)) = (w.next(), w.next(), w.next()) else {
                crate::kprintln!("usage: afrilink profile <ethN> primary|backup ethernet|starlink|mbim|usbnet|pppoe|wifi");
                return;
            };
            let Some(if_idx) = parse_eth_idx(ifs) else {
                crate::kprintln!("[afrilink] bad interface (expected eth0..eth7)");
                return;
            };
            let role = match rs {
                "primary" => crate::afrilink::WanRole::Primary,
                "backup" => crate::afrilink::WanRole::Backup,
                "unused" | "off" => crate::afrilink::WanRole::Unused,
                _ => {
                    crate::kprintln!("[afrilink] role must be primary or backup");
                    return;
                }
            };
            let Some(prof) = crate::afrilink::WanProfile::from_str(ps) else {
                crate::kprintln!("[afrilink] unknown profile '{}'", ps);
                return;
            };
            // SAFETY: single-core kernel context.
            unsafe {
                if let Some(m) = afrilink_or_init() {
                    if m.configure_wan(if_idx, role, prof) {
                        if role != crate::afrilink::WanRole::Unused {
                            let _ = crate::nic::set_zone(if_idx, crate::nic::NicZone::Wan);
                            let _ = crate::nic::set_mtu(if_idx, m.wans[if_idx].mtu);
                        }
                        afrilink_sync_afriwall(false);
                        rx_demux_sync_active();
                        crate::kprintln!("[afrilink] eth{}: role={} profile={} mtu={}", if_idx, role.name(), prof.name(), m.wans[if_idx].mtu);
                    }
                }
            }
        }
        "dhcp" => {
            let mut w = rest.split_whitespace();
            let Some(ifs) = w.next() else {
                crate::kprintln!("usage: afrilink dhcp <ethN> [v6pd]");
                return;
            };
            let Some(if_idx) = parse_eth_idx(ifs) else {
                crate::kprintln!("[afrilink] bad interface (expected eth0..eth7)");
                return;
            };
            let v6pd = w.next().is_some_and(|x| x.eq_ignore_ascii_case("v6pd"));
            let now_ms = afrilink_now_ms();
            // SAFETY: single-core kernel context.
            unsafe {
                if let Some(m) = afrilink_or_init() {
                    if m.start_dhcpv4(if_idx, v6pd, now_ms) {
                        rx_demux_sync_active();
                        afrilink_tick();
                        crate::kprintln!("[afrilink] eth{}: dhcp started (v6pd={})", if_idx, v6pd);
                    } else {
                        crate::kprintln!("[afrilink] eth{}: configure WAN profile first", if_idx);
                    }
                }
            }
        }
        "probe" => {
            let mut w = rest.split_whitespace();
            let Some(ifs) = w.next() else {
                crate::kprintln!("usage: afrilink probe <ethN> [target_ip [interval_ms [misses]]]");
                return;
            };
            let Some(if_idx) = parse_eth_idx(ifs) else {
                crate::kprintln!("[afrilink] bad interface (expected eth0..eth7)");
                return;
            };
            let target = w.next().and_then(afriwall_parse_ip).unwrap_or([0; 4]);
            let interval = w.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(500);
            let misses = w.next().and_then(|s| s.parse::<u8>().ok()).unwrap_or(3);
            let now_ms = afrilink_now_ms();
            // SAFETY: single-core kernel context.
            unsafe {
                if let Some(m) = afrilink_or_init() {
                    if m.start_probes(if_idx, target, interval, misses, now_ms) {
                        rx_demux_sync_active();
                        afrilink_tick();
                        crate::kprintln!("[afrilink] eth{}: health probes started (interval={}ms misses={})", if_idx, interval, misses);
                    }
                }
            }
        }
        "failover" => {
            let hold_ms = rest.parse::<u64>().ok();
            // SAFETY: single-core kernel context.
            unsafe {
                if let Some(m) = afrilink_or_init() {
                    if let Some(h) = hold_ms {
                        m.failback_hold_ms = h.clamp(200, 120_000);
                    }
                    afrilink_tick();
                    crate::kprintln!(
                        "[afrilink] failover: failback_hold_ms={} active_wan={} failovers={} failbacks={}",
                        m.failback_hold_ms,
                        m.active_wan.map_or(-1isize, |i| i as isize),
                        m.failover_count,
                        m.failback_count
                    );
                }
            }
        }
        "pppoe" => {
            let mut w = rest.split_whitespace();
            let Some(ifs) = w.next() else {
                crate::kprintln!("usage: afrilink pppoe <ethN> [primary|backup]");
                return;
            };
            let Some(if_idx) = parse_eth_idx(ifs) else {
                crate::kprintln!("[afrilink] bad interface (expected eth0..eth7)");
                return;
            };
            let role = match w.next() {
                Some("backup") => crate::afrilink::WanRole::Backup,
                _ => crate::afrilink::WanRole::Primary,
            };
            let mut user_buf = [0u8; 64];
            let mut sec_buf = [0u8; 64];
            let mut ulen = 0usize;
            let mut slen = 0usize;
            if let Some(u_arg) = w.next() {
                let ub = u_arg.as_bytes();
                ulen = ub.len().min(user_buf.len());
                user_buf[..ulen].copy_from_slice(&ub[..ulen]);
                if let Some(s_arg) = w.next() {
                    let sb = s_arg.as_bytes();
                    slen = sb.len().min(sec_buf.len());
                    sec_buf[..slen].copy_from_slice(&sb[..slen]);
                }
            } else if crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
                let mut fbuf = [0u8; 128];
                if let Some(n) = crate::qemu::fw_cfg_read_file(b"opt/afrisovera/pppoe-test-auth", &mut fbuf) {
                    if let Ok(text) = core::str::from_utf8(&fbuf[..n]) {
                        let (u, s) = text.split_once(':').unwrap_or((text, ""));
                        let ub = u.trim().as_bytes();
                        ulen = ub.len().min(user_buf.len());
                        user_buf[..ulen].copy_from_slice(&ub[..ulen]);
                        let sb = s.trim().as_bytes();
                        slen = sb.len().min(sec_buf.len());
                        sec_buf[..slen].copy_from_slice(&sb[..slen]);
                    }
                    crate::drbg::wipe(&mut fbuf);
                }
            }
            let now_ms = afrilink_now_ms();
            // SAFETY: single-core kernel context.
            unsafe {
                if let Some(m) = afrilink_or_init() {
                    let ok = m.start_pppoe(if_idx, role, &user_buf[..ulen], &sec_buf[..slen], now_ms);
                    crate::drbg::wipe(&mut user_buf);
                    crate::drbg::wipe(&mut sec_buf);
                    if ok {
                        let _ = crate::nic::set_zone(if_idx, crate::nic::NicZone::Wan);
                        let _ = crate::nic::set_mtu(if_idx, crate::pppoe_proto::PPPOE_MRU);
                        afrilink_sync_afriwall(false);
                        rx_demux_sync_active();
                        afrilink_tick();
                        crate::kprintln!("[afrilink] eth{}: pppoe discovery started (role={}, mru=1492)", if_idx, role.name());
                    }
                }
            }
        }
        "mbim" => {
            let mut w = rest.split_whitespace();
            let sub2 = w.next().unwrap_or("status");
            match sub2 {
                "selftest" => {
                    let ok = crate::mbim_proto::selftest_verify();
                    crate::kprintln!("[afrilink] mbim selftest: {} (IPS0 L2 synthesis, NTH16/NDP16 loop guard, Basic Connect CIDs, not yet tried on real hardware)", if ok { "PASS" } else { "FAIL" });
                }
                _ => {
                    crate::nic::sync_usb_slots();
                    let mut any = false;
                    for u in 0..crate::xhci::net_cap() {
                        if crate::xhci::net_mbim_on(u) {
                            any = true;
                            let mut info = [0u8; 128];
                            let caps_ok = crate::xhci::mbim_basic_command(u, crate::mbim_proto::CID_DEVICE_CAPS, crate::mbim_proto::CMD_QUERY, &[], &mut info).is_some();
                            crate::kprintln!("[afrilink] mbim usb{}: active caps_query={} (not yet tried on real hardware)", u, caps_ok);
                        }
                    }
                    if !any {
                        crate::kprintln!("[afrilink] mbim: no CDC-MBIM modem present (not yet tried on real hardware)");
                    }
                }
            }
        }
        "selftest" => {
            let res = crate::afrilink::selftest_verify_step();
            let mut mask_ok = true;
            for (raw, must_hide, must_keep) in [
                (&b"afrisovera> afrilink mbim my.apn.net\n"[..], &b"my.apn.net"[..], &b"afrilink mbim "[..]),
                (&b"afrisovera> afrilink mbim status\n"[..], &b""[..], &b"status"[..]),
                (&b"afrisovera> afrilink mbim selftest\n"[..], &b""[..], &b"selftest"[..]),
                (&b"afrisovera> afrilink pppoe badu badp\n"[..], &b"badu"[..], &b"afrilink pppoe "[..]),
                (&b"afrisovera> afrilink pppoe eth0 primary u p\n"[..], &b"primary"[..], &b"afrilink pppoe eth0 "[..]),
            ] {
                let mut buf = [0u8; 64];
                let n = raw.len().min(buf.len());
                buf[..n].copy_from_slice(&raw[..n]);
                crate::report::mask_all(&mut buf[..n]);
                if !must_hide.is_empty() && buf[..n].windows(must_hide.len()).any(|w| w == must_hide) {
                    mask_ok = false;
                }
                if !buf[..n].windows(must_keep.len()).any(|w| w == must_keep) {
                    mask_ok = false;
                }
            }
            match (res, mask_ok) {
                (Ok(()), true) => crate::kprintln!(
                    "[afrilink] selftest: PASS (failover<2s starlink=5s->300s_cgnat dish=192.168.100.1 handover=18s pppoe=1492/1452 mbim=ips0 mask=ok)"
                ),
                (Err(step), _) => crate::kprintln!(
                    "[afrilink] selftest: FAIL step={} (failover<2s starlink=5s->300s_cgnat dish=192.168.100.1 handover=18s pppoe=1492/1452 mbim=ips0)",
                    step
                ),
                (Ok(()), false) => crate::kprintln!(
                    "[afrilink] selftest: FAIL step=mask (failover<2s starlink=5s->300s_cgnat dish=192.168.100.1 handover=18s pppoe=1492/1452 mbim=ips0)"
                ),
            }
        }
        _ => {
            crate::kprintln!("afrilink: usage: afrilink status|enable|disable|profile <ethN role prof>|dhcp <ethN> [v6pd]|probe <ethN> [ip ms misses]|failover [hold_ms]|pppoe <ethN> [role]|mbim [status|selftest]|selftest");
        }
    }
}

// ---------------------------------------------------------------------------
// AfriSpot SC-11b: Sovereign Router, 802.1Q Guest/IoT VLANs, Ring-3 DHCP/RA,
// & Non-DFS 2.4 GHz WPA2-CCMP Hotspot (fail-closed to wired/VLAN router).
// ---------------------------------------------------------------------------

#[cfg(feature = "pc")]
struct AfriSpotState {
    enabled: bool,
    ap: crate::wlan::ap::ApHost,
    ap_hw_mode: bool,
    ap_channel: u8,
    ap_fail_reason: &'static str,
    last_beacon_ms: u64,
}

#[cfg(feature = "pc")]
impl AfriSpotState {
    fn new_boxed() -> alloc::boxed::Box<Self> {
        alloc::boxed::Box::new(Self {
            enabled: true,
            ap: crate::wlan::ap::ApHost::new(),
            ap_hw_mode: false,
            ap_channel: 0,
            ap_fail_reason: "not started",
            last_beacon_ms: 0,
        })
    }
}

#[cfg(feature = "pc")]
struct AfriSpotPumpScratch {
    rx: [u8; 2048],
    bcn: [u8; 256],
    eth: [[u8; 1600]; 4],
    eth_len: [usize; 4],
}

#[cfg(feature = "pc")]
static mut AFRISPOT: Option<alloc::boxed::Box<AfriSpotState>> = None;
#[cfg(feature = "pc")]
static mut AFRISPOT_PUMP: Option<alloc::boxed::Box<AfriSpotPumpScratch>> = None;

#[cfg(feature = "pc")]
pub fn afrispot_enabled() -> bool {
    // SAFETY: single-core kernel context.
    unsafe { (*addr_of!(AFRISPOT)).as_ref().is_some_and(|s| s.enabled) }
}

#[cfg(feature = "pc")]
unsafe fn afrispot_ap_active() -> bool {
    (*addr_of!(AFRISPOT))
        .as_ref()
        .is_some_and(|s| s.enabled && s.ap.active)
}

#[cfg(feature = "pc")]
unsafe fn afrispot_ap_bssid() -> Option<[u8; 6]> {
    (*addr_of!(AFRISPOT))
        .as_ref()
        .filter(|s| s.enabled && s.ap.active)
        .map(|s| s.ap.bssid)
}

#[cfg(feature = "pc")]
unsafe fn afrispot_ap_has_sta(mac: &[u8; 6]) -> bool {
    (*addr_of!(AFRISPOT))
        .as_ref()
        .is_some_and(|s| s.enabled && s.ap.active && s.ap.has_authorized_sta(mac))
}

#[cfg(feature = "pc")]
unsafe fn afrispot_ap_tx_eth(eth: &[u8]) -> bool {
    let Some(s) = (*addr_of_mut!(AFRISPOT)).as_deref_mut() else {
        return false;
    };
    if !s.enabled || !s.ap.active {
        return false;
    }
    s.ap.tx_eth(eth, &mut |air_frame| {
        let _ = crate::iwm::tx(air_frame);
    })
}

#[cfg(feature = "pc")]
unsafe fn afrispot_ap_tx_if_match(dst_mac: &[u8; 6], eth: &[u8]) -> bool {
    if afrispot_ap_has_sta(dst_mac) {
        return afrispot_ap_tx_eth(eth);
    }
    false
}

/// Poll hardware `iwm` SoftAP RX frames into `ApHost::on_rx` and emit periodic 100 ms beacons,
/// staging decrypted Ethernet frames outside `&mut AfriSpotState` before calling `rx_demux_frame`.
#[cfg(feature = "pc")]
#[inline(never)]
unsafe fn afrispot_ap_pump() {
    let hw_active = (*addr_of!(AFRISPOT))
        .as_ref()
        .is_some_and(|s| s.enabled && s.ap_hw_mode && s.ap.active);
    if !hw_active {
        return;
    }
    if (*addr_of!(AFRISPOT_PUMP)).is_none() {
        *addr_of_mut!(AFRISPOT_PUMP) = Some(alloc::boxed::Box::new(AfriSpotPumpScratch {
            rx: [0; 2048],
            bcn: [0; 256],
            eth: [[0; 1600]; 4],
            eth_len: [0; 4],
        }));
    }
    let Some(pump) = (*addr_of_mut!(AFRISPOT_PUMP)).as_deref_mut() else {
        return;
    };
    crate::iwm::poll();
    let mut out_count = 0usize;
    {
        let Some(s) = (*addr_of_mut!(AFRISPOT)).as_deref_mut() else {
            return;
        };
        if !s.enabled || !s.ap_hw_mode || !s.ap.active {
            return;
        }
        let now_ms = crate::timer::monotonic_ns() / 1_000_000;
        if now_ms.wrapping_sub(s.last_beacon_ms) >= 100 {
            s.last_beacon_ms = now_ms;
            if let Some(blen) = s.ap.beacon_frame(&mut pump.bcn) {
                let _ = crate::iwm::tx(&pump.bcn[..blen]);
            }
        }
        let mut rng_cb = |nonce: &mut [u8; 32]| crate::rng::fill_secret(nonce).is_ok();
        let mut budget = 16usize;
        while budget > 0 && out_count < pump.eth.len() {
            budget -= 1;
            let Some((rx_len, _, _)) = crate::iwm::pop(&mut pump.rx) else {
                break;
            };
            if rx_len == 0 || rx_len > pump.rx.len() {
                continue;
            }
            s.ap.on_rx(
                &pump.rx[..rx_len],
                &mut rng_cb,
                &mut |air_tx| {
                    let _ = crate::iwm::tx(air_tx);
                },
                &mut |eth_fr| {
                    if out_count < pump.eth.len() && eth_fr.len() <= pump.eth[0].len() {
                        pump.eth[out_count][..eth_fr.len()].copy_from_slice(eth_fr);
                        pump.eth_len[out_count] = eth_fr.len();
                        out_count += 1;
                    }
                },
            );
        }
    }
    pump.rx.fill(0);
    let ap_if = crate::nic::find_by_zone(crate::nic::NicZone::Lan).unwrap_or(1);
    for i in 0..out_count {
        let n = pump.eth_len[i];
        rx_demux_frame(ap_if, crate::nic::NicZone::Lan, &pump.eth[i][..n]);
        crate::drbg::wipe(&mut pump.eth[i][..n]);
        pump.eth_len[i] = 0;
    }
}

/// Read active `AfriLink` `/56` `DHCPv6 IA_PD` prefix and LAN DNS IP for `SYS_LAN_PD_GET` (`88`).
#[cfg(feature = "pc")]
pub fn afrilink_lan_pd_info() -> ([u8; 16], u8, bool, [u8; 4]) {
    let dns_ip = crate::nic::find_by_zone(crate::nic::NicZone::Lan)
        .and_then(crate::nic::slot)
        .map(|s| if s.ip != [0; 4] { s.ip } else { [192, 168, 50, 1] })
        .unwrap_or([192, 168, 50, 1]);
    // SAFETY: single-core kernel context.
    unsafe {
        if let Some(mgr) = (*addr_of!(AFRILINK)).as_ref() {
            if mgr.enabled {
                if let Some(idx) = mgr.active_wan {
                    let w = &mgr.wans[idx];
                    if w.ipv6_pd_len > 0 && w.ipv6_pd_len <= 64 {
                        return (w.ipv6_pd_prefix, w.ipv6_pd_len, true, dns_ip);
                    }
                }
                for w in &mgr.wans {
                    if w.configured && w.ipv6_pd_len > 0 && w.ipv6_pd_len <= 64 {
                        return (w.ipv6_pd_prefix, w.ipv6_pd_len, true, dns_ip);
                    }
                }
            }
        }
    }
    ([0; 16], 0, false, dns_ip)
}

/// Transmit an ICMPv6 Router Advertisement (`fe80::1 -> ff02::1`, hop limit `255`) on LAN/VLAN interfaces only.
#[cfg(feature = "pc")]
pub fn srv_send_icmpv6_ra(vlan_id: u16, icmpv6: &[u8]) -> Result<(), i32> {
    if vlan_id > 4094 || icmpv6.len() < 16 || icmpv6.len() > 512 || icmpv6[0] != 134 || icmpv6[1] != 0 {
        return Err(-5); // E_INVAL
    }
    let plen = icmpv6.len();
    let mut pkt = [0u8; 18 + 40 + 512];
    let src_v6: [u8; 16] = [0xFE, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
    let dst_v6: [u8; 16] = [0xFF, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];

    // IPv6 header (40 bytes at offset 14).
    pkt[14] = 0x60;
    pkt[18..20].copy_from_slice(&(plen as u16).to_be_bytes());
    pkt[20] = 58; // Next Header: ICMPv6
    pkt[21] = 255; // Hop Limit: 255 (RFC 4861)
    pkt[22..38].copy_from_slice(&src_v6);
    pkt[38..54].copy_from_slice(&dst_v6);
    pkt[54..54 + plen].copy_from_slice(icmpv6);
    pkt[56] = 0;
    pkt[57] = 0;

    // RFC 4443 / 2460 pseudo-header ICMPv6 checksum.
    let mut sum = inet_sum_add(0, &src_v6);
    sum = inet_sum_add(sum, &dst_v6);
    sum = inet_sum_add(sum, &(plen as u32).to_be_bytes());
    sum = inet_sum_add(sum, &[0, 0, 0, 58]);
    sum = inet_sum_add(sum, &pkt[54..54 + plen]);
    let ck = inet_sum_fold(sum);
    pkt[56..58].copy_from_slice(&ck.to_be_bytes());

    let mut sent_any = false;
    for if_idx in 0..crate::nic::count() {
        let Some(sl) = crate::nic::slot(if_idx) else { continue };
        if sl.zone != crate::nic::NicZone::Lan {
            continue;
        }
        let mut frame = [0u8; 18 + 40 + 512];
        let base_len = 14 + 40 + plen;
        frame[0..6].copy_from_slice(&[0x33, 0x33, 0x00, 0x00, 0x00, 0x01]);
        frame[6..12].copy_from_slice(&sl.mac);
        frame[12] = 0x86;
        frame[13] = 0xDD;
        frame[14..base_len].copy_from_slice(&pkt[14..14 + 40 + plen]);
        let tx_len = eth_insert_vlan(&mut frame, base_len, vlan_id);
        // SAFETY: single-core kernel context.
        unsafe { tx_via_sqm_or_raw(if_idx, &frame[..tx_len]) };
        sent_any = true;
    }
    if vlan_id <= 1 {
        // SAFETY: single-core kernel context.
        if let Some(bssid) = unsafe { afrispot_ap_bssid() } {
            let mut frame = [0u8; 18 + 40 + 512];
            let base_len = 14 + 40 + plen;
            frame[0..6].copy_from_slice(&[0x33, 0x33, 0x00, 0x00, 0x00, 0x01]);
            frame[6..12].copy_from_slice(&bssid);
            frame[12] = 0x86;
            frame[13] = 0xDD;
            frame[14..base_len].copy_from_slice(&pkt[14..14 + 40 + plen]);
            let tx_len = eth_insert_vlan(&mut frame, base_len, vlan_id);
            if unsafe { afrispot_ap_tx_eth(&frame[..tx_len]) } {
                sent_any = true;
            }
        }
    }
    if sent_any { Ok(()) } else { Err(-11) }
}

#[cfg(feature = "pc")]
pub fn afrispot_enable() -> bool {
    if !afriwall_enabled() && !afriwall_enable() {
        crate::kprintln!("[afrispot] enable failed: could not enable AfriWall");
        return false;
    }
    // SAFETY: single-core kernel context.
    unsafe {
        if (*addr_of!(AFRISPOT)).is_none() {
            *addr_of_mut!(AFRISPOT) = Some(AfriSpotState::new_boxed());
        } else if let Some(ref mut s) = *addr_of_mut!(AFRISPOT) {
            s.enabled = true;
        }
        if let Some(l) = crate::nic::find_by_zone(crate::nic::NicZone::Lan) {
            if let Some(sl) = crate::nic::slot(l) {
                if sl.ip == [0; 4] {
                    let _ = crate::nic::set_ip(l, [192, 168, 50, 1], [255, 255, 255, 0]);
                }
            }
        }
        rx_demux_sync_active();
    }
    crate::kprintln!("[afrispot] enabled (lan=192.168.50.1/24 vlan20=guest:192.168.60.1/24 vlan30=iot:192.168.70.1/24 iot_egress=offline)");
    true
}

#[cfg(feature = "pc")]
pub fn afrispot_disable() {
    crate::iwm::stop_ap();
    // SAFETY: single-core kernel context.
    unsafe {
        if let Some(ref mut s) = *addr_of_mut!(AFRISPOT) {
            s.ap.stop();
            s.enabled = false;
        }
        *addr_of_mut!(AFRISPOT) = None;
        *addr_of_mut!(AFRISPOT_PUMP) = None;
        rx_demux_sync_active();
    }
    crate::kprintln!("[afrispot] disabled (AP keys wiped)");
}

#[cfg(feature = "pc")]
fn afrispot_parse_ipv4(s: &str) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut parts = s.split('.');
    for slot in &mut out {
        *slot = parts.next()?.parse::<u8>().ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(out)
}

#[cfg(feature = "pc")]
fn afrispot_parse_cidr(s: &str) -> Option<crate::afriwall::CidrRule> {
    let (net_port, port_part) = match s.split_once(':') {
        Some((a, b)) => (a, Some(b)),
        None => (s, None),
    };
    let (ip_s, pfx_s) = net_port.split_once('/')?;
    let net = afrispot_parse_ipv4(ip_s)?;
    let prefix = pfx_s.parse::<u8>().ok()?;
    if prefix > 32 {
        return None;
    }
    let (pmin, pmax) = if let Some(ps) = port_part {
        let p = ps.parse::<u16>().ok()?;
        (p, p)
    } else {
        (1, 65535)
    };
    Some(crate::afriwall::CidrRule::new(net, prefix, pmin, pmax, 0xFF))
}

#[cfg(feature = "pc")]
fn afrispot_selftest() {
    use crate::afriwall::{
        AfriWall, AfriWallVerdict, CidrRule, DropReason, EgressPolicy, Zone, PROTO_MASK_TCP, PROTO_TCP,
    };

    let mut pass = true;
    let mut step = "init";

    // 1. Non-DFS {1, 6, 11} enforcement (channels 36 and 52 DFS refused).
    if !crate::iwm_cmd::is_allowed_ap_channel(1)
        || !crate::iwm_cmd::is_allowed_ap_channel(6)
        || !crate::iwm_cmd::is_allowed_ap_channel(11)
        || crate::iwm_cmd::is_allowed_ap_channel(36)
        || crate::iwm_cmd::is_allowed_ap_channel(52)
        || crate::iwm_cmd::mac_ap_ctx_cmd(1, [2; 6], [2; 6], 52, 100, 1).is_some()
    {
        pass = false;
        step = "non-dfs";
    }

    // 2. SrvConn.local_ip retention while AfriLink WAN is active.
    let mut c = SrvConn::empty();
    c.local_ip = [192, 168, 50, 1];
    c.vlan_id = 20;
    if c.local_ip != [192, 168, 50, 1] || c.vlan_id != 20 {
        pass = false;
        step = "local_ip";
    }
    c.clear();
    if c.local_ip != [0; 4] || c.vlan_id != 0 {
        pass = false;
        step = "local_ip_clear";
    }

    // 3. Guest (VLAN 20) & IoT (VLAN 30) isolation + QinQ drop.
    let mut buf = [0u8; 256];
    let Some(mut fw) = AfriWall::try_new([203, 0, 113, 10], [192, 168, 50, 1], [192, 168, 50, 0], [255, 255, 255, 0]) else {
        crate::kprintln!("[afrispot] selftest: FAIL (OOM)");
        return;
    };
    if fw.iot_egress != EgressPolicy::Offline {
        pass = false;
        step = "iot_default_offline";
    }
    // Guest -> LAN 192.168.50.10 must drop.
    let n = afriwall_build_test_frame(&mut buf, Some(20), 64, PROTO_TCP, [192, 168, 60, 100], [192, 168, 50, 10], 50000, 80, 0x02, 1, 0, &[]);
    if !matches!(fw.eval_packet(Zone::Guest, &buf[..n], 100, 10), AfriWallVerdict::Drop(DropReason::EgressPolicyDenied)) {
        pass = false;
        step = "guest_to_lan";
    }
    // Guest -> router admin port 192.168.60.1:80 must drop.
    let n = afriwall_build_test_frame(&mut buf, Some(20), 64, PROTO_TCP, [192, 168, 60, 100], [192, 168, 60, 1], 50001, 80, 0x02, 1, 0, &[]);
    if !matches!(fw.eval_packet(Zone::Guest, &buf[..n], 101, 10), AfriWallVerdict::Drop(DropReason::EgressPolicyDenied)) {
        pass = false;
        step = "guest_admin";
    }
    // Guest -> WAN public IP must SNAT preserving vlan=20.
    let n = afriwall_build_test_frame(&mut buf, Some(20), 64, PROTO_TCP, [192, 168, 60, 100], [93, 184, 216, 34], 50002, 443, 0x02, 1, 0, &[]);
    if !matches!(fw.eval_packet(Zone::Guest, &buf[..n], 102, 10), AfriWallVerdict::NatRewrite(rw) if rw.vlan == 20 && rw.is_snat) {
        pass = false;
        step = "guest_wan_snat";
    }
    // IoT Offline drops WAN; Allowlist permits allowlisted target while blocking LAN & Guest.
    let n = afriwall_build_test_frame(&mut buf, Some(30), 64, PROTO_TCP, [192, 168, 70, 100], [93, 184, 216, 34], 50003, 443, 0x02, 1, 0, &[]);
    if !matches!(fw.eval_packet(Zone::IoT, &buf[..n], 103, 10), AfriWallVerdict::Drop(DropReason::EgressPolicyDenied)) {
        pass = false;
        step = "iot_offline_drop";
    }
    fw.iot_egress = EgressPolicy::allowlist(&[CidrRule::new([93, 184, 216, 34], 32, 443, 443, PROTO_MASK_TCP)]);
    if !matches!(fw.eval_packet(Zone::IoT, &buf[..n], 104, 10), AfriWallVerdict::NatRewrite(rw) if rw.vlan == 30) {
        pass = false;
        step = "iot_allowlist";
    }
    let n_iot_lan = afriwall_build_test_frame(&mut buf, Some(30), 64, PROTO_TCP, [192, 168, 70, 100], [192, 168, 50, 10], 50004, 80, 0x02, 1, 0, &[]);
    if !matches!(fw.eval_packet(Zone::IoT, &buf[..n_iot_lan], 105, 10), AfriWallVerdict::Drop(DropReason::EgressPolicyDenied)) {
        pass = false;
        step = "iot_to_lan";
    }
    let n_iot_guest = afriwall_build_test_frame(&mut buf, Some(30), 64, PROTO_TCP, [192, 168, 70, 100], [192, 168, 60, 10], 50005, 80, 0x02, 1, 0, &[]);
    if !matches!(fw.eval_packet(Zone::IoT, &buf[..n_iot_guest], 106, 10), AfriWallVerdict::Drop(DropReason::EgressPolicyDenied)) {
        pass = false;
        step = "iot_to_guest";
    }
    // Cross-VLAN BCP 38 source-IP spoofing from Guest (VLAN 20) & IoT (VLAN 30) must drop as Bcp38Spoof.
    let n_guest_spoof = afriwall_build_test_frame(&mut buf, Some(20), 64, PROTO_TCP, [192, 168, 50, 100], [93, 184, 216, 34], 50006, 443, 0x02, 1, 0, &[]);
    if !matches!(fw.eval_packet(Zone::Guest, &buf[..n_guest_spoof], 107, 10), AfriWallVerdict::Drop(DropReason::Bcp38Spoof)) {
        pass = false;
        step = "guest_bcp38_spoof";
    }
    let n_guest_dhcp_spoof = afriwall_build_test_frame(&mut buf, Some(20), 64, crate::afriwall::PROTO_UDP, [192, 168, 50, 100], [255, 255, 255, 255], 68, 67, 0, 1, 0, &[]);
    if !matches!(fw.eval_packet(Zone::Guest, &buf[..n_guest_dhcp_spoof], 108, 10), AfriWallVerdict::Drop(DropReason::Bcp38Spoof)) {
        pass = false;
        step = "guest_dhcp_bcp38_spoof";
    }
    let n_iot_spoof = afriwall_build_test_frame(&mut buf, Some(30), 64, PROTO_TCP, [192, 168, 50, 100], [93, 184, 216, 34], 50007, 443, 0x02, 1, 0, &[]);
    if !matches!(fw.eval_packet(Zone::IoT, &buf[..n_iot_spoof], 109, 10), AfriWallVerdict::Drop(DropReason::Bcp38Spoof)) {
        pass = false;
        step = "iot_bcp38_spoof";
    }
    // VLAN-scoped LAN_ARP_CACHE must reject spoofed 192.168.50.100 from VLAN 20 and isolate VLANs.
    // SAFETY: single-core selftest context; snapshot and restore LAN_ARP_CACHE.
    unsafe {
        let saved_cache = *addr_of!(LAN_ARP_CACHE);
        let saved_next = *addr_of!(LAN_ARP_NEXT);
        *addr_of_mut!(LAN_ARP_CACHE) = [([0; 4], [0; 6], 0, 0); 16];
        *addr_of_mut!(LAN_ARP_NEXT) = 0;
        let lan_mac = [0x02, 0x50, 0x00, 0x00, 0x00, 0x10];
        let spoof_mac = [0x02, 0xDE, 0xAD, 0x00, 0x00, 0x20];
        let guest_mac = [0x02, 0x60, 0x00, 0x00, 0x00, 0x20];
        lan_arp_put_vlan([192, 168, 50, 100], lan_mac, 1, 0);
        lan_arp_put_vlan([192, 168, 50, 100], spoof_mac, 1, 20);
        lan_arp_put_vlan([192, 168, 60, 100], guest_mac, 1, 20);
        if lan_arp_get_vlan(&[192, 168, 50, 100], 0) != Some((lan_mac, 1))
            || lan_arp_get_vlan(&[192, 168, 50, 100], 20).is_some()
            || lan_arp_get_vlan(&[192, 168, 60, 100], 0).is_some()
            || lan_arp_get_vlan(&[192, 168, 60, 100], 20) != Some((guest_mac, 1))
        {
            pass = false;
            step = "vlan_arp_isolation";
        }
        *addr_of_mut!(LAN_ARP_CACHE) = saved_cache;
        *addr_of_mut!(LAN_ARP_NEXT) = saved_next;
    }
    // Nested QinQ must drop.
    let mut unvlan = [0u8; 1600];
    let mut qinq = [0u8; 64];
    qinq[12] = 0x81;
    qinq[13] = 0x00;
    qinq[14] = 0x00;
    qinq[15] = 20;
    qinq[16] = 0x81;
    qinq[17] = 0x00;
    if eth_vlan_strip(&qinq, &mut unvlan).is_ok() {
        pass = false;
        step = "qinq_drop";
    }

    // 4. report masking for afrispot typed & printed lines.
    for (raw, must_hide, must_keep) in [
        (&b"afrisovera> afrispot ap SecretHotspot 6\n"[..], &b"SecretHotspot"[..], &b"afrispot ap "[..]),
        (&b"afrisovera> afrispot status\n"[..], &b""[..], &b"afrispot status"[..]),
        (&b"[afrispot] ap started ssid='SecretHotspot' ch=6\n"[..], &b"SecretHotspot"[..], &b"[afrispot] ap started"[..]),
        (&b"passphrase for 'SecretHotspot' (it is not shown): \n"[..], &b"SecretHotspot"[..], &b"[a passphrase prompt, left out]"[..]),
    ] {
        let mut mb = [0u8; 80];
        let mn = raw.len().min(mb.len());
        mb[..mn].copy_from_slice(&raw[..mn]);
        crate::report::mask_all(&mut mb[..mn]);
        if !must_hide.is_empty() && mb[..mn].windows(must_hide.len()).any(|w| w == must_hide) {
            pass = false;
            step = "report_mask_hide";
        }
        if !mb[..mn].windows(must_keep.len()).any(|w| w == must_keep) {
            pass = false;
            step = "report_mask_keep";
        }
    }

    // 5. Optional wifi-sim full AP handshake + CCMP + wipe check.
    if crate::air::sim_ap_active() {
        let mut ap = alloc::boxed::Box::new(crate::wlan::ap::ApHost::new());
        let mut eph = [0u8; 32];
        let _ = crate::rng::fill_secret(&mut eph);
        let mut hex = [0u8; 64];
        const HEX: &[u8; 16] = b"0123456789abcdef";
        for i in 0..32 {
            hex[i * 2] = HEX[(eph[i] >> 4) as usize];
            hex[i * 2 + 1] = HEX[(eph[i] & 0xF) as usize];
        }
        crate::drbg::wipe(&mut eph);
        let mut sim_rng = |b: &mut [u8]| crate::rng::fill_secret(b).is_ok();
        let sim_res = crate::air::sim_ap_wire_test(&mut ap, &mut hex, b"AfriSpot-Sim", 6, &mut sim_rng);
        crate::drbg::wipe(&mut hex);
        if let Err(why) = sim_res {
            crate::kprintln!("[afrispot] wifi-sim AP wire test FAIL: {}", why);
            pass = false;
            step = "wifi_sim_ap";
        }
    }

    crate::kprintln!(
        "[afrispot] selftest: {} (step={} non_dfs=1,6,11 vlan20_guest=wan_only vlan30_iot=offline qinq=drop local_ip=ok mask=ok)",
        if pass { "PASS" } else { "FAIL" },
        step
    );
}

#[cfg(feature = "pc")]
pub fn afrispot_cmd(args: &str) {
    let trimmed = args.trim();
    let (sub, rest) = trimmed.split_once(' ').unwrap_or((trimmed, ""));
    let rest = rest.trim();
    match sub {
        "" | "status" => {
            // SAFETY: single-core kernel context.
            unsafe {
                match (*addr_of!(AFRISPOT)).as_ref() {
                    Some(s) => crate::kprintln!(
                        "[afrispot] status: enabled={} ap_active={} hw_mode={} ch={} stas={} ({})",
                        s.enabled, s.ap.active, s.ap_hw_mode, s.ap_channel, s.ap.associated_count(), s.ap_fail_reason
                    ),
                    None => crate::kprintln!("[afrispot] status: disabled (0 B allocated)"),
                }
            }
        }
        "enable" => {
            let _ = afrispot_enable();
        }
        "disable" => afrispot_disable(),
        "run" => crate::proc::afrispot_run(false),
        "serve" => crate::proc::afrispot_run(true),
        "iot-allow" => {
            // SAFETY: single-core kernel context.
            unsafe {
                let Some(ref mut fw) = *addr_of_mut!(AFRIWALL) else {
                    crate::kprintln!("[afrispot] enable router first (`afrispot enable`)");
                    return;
                };
                match rest {
                    "off" | "offline" => {
                        fw.iot_egress = crate::afriwall::EgressPolicy::Offline;
                        crate::kprintln!("[afrispot] vlan30 iot_egress=offline");
                    }
                    cidr => {
                        let Some(rule) = afrispot_parse_cidr(cidr) else {
                            crate::kprintln!("usage: afrispot iot-allow off|<ip/prefix[:port]>");
                            return;
                        };
                        fw.iot_egress = crate::afriwall::EgressPolicy::allowlist(&[rule]);
                        crate::kprintln!("[afrispot] vlan30 iot_egress=allowlist({})", cidr);
                    }
                }
            }
        }
        "ap" => {
            let mut w = rest.split_whitespace();
            let Some(ssid) = w.next() else {
                crate::kprintln!("usage: afrispot ap <ssid> [1|6|11]");
                return;
            };
            if ssid.is_empty() || ssid.len() > 32 {
                crate::kprintln!("[afrispot] ap refused: SSID must be 1..=32 bytes");
                return;
            }
            let ch = match w.next() {
                Some(cs) => match cs.parse::<u8>() {
                    Ok(v) => v,
                    Err(_) => {
                        crate::kprintln!("[afrispot] ap refused: invalid channel");
                        return;
                    }
                },
                None => 6,
            };
            if !crate::iwm_cmd::is_allowed_ap_channel(ch) {
                crate::kprintln!(
                    "[afrispot] ap channel {} refused: only non-DFS 2.4 GHz channels 1, 6, 11 are permitted",
                    ch
                );
                return;
            }
            if !crate::wlan::crypto::kat_passed() {
                crate::wifi::selftest();
                if !crate::wlan::crypto::kat_passed() {
                    crate::kprintln!("[afrispot] ap refused: Wi-Fi crypto selftest failed");
                    return;
                }
            }
            let mut pass = [0u8; 64];
            let mut plen = 0usize;
            if crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
                let mut fbuf = [0u8; 128];
                if let Some(n) = crate::qemu::fw_cfg_read_file(b"opt/afrisovera/hotspot-test-auth", &mut fbuf) {
                    if let Ok(text) = core::str::from_utf8(&fbuf[..n]) {
                        let (fssid, fpass) = text.split_once(':').unwrap_or(("", text));
                        if fssid.trim() == ssid {
                            let pb = fpass.trim().as_bytes();
                            plen = pb.len().min(pass.len());
                            pass[..plen].copy_from_slice(&pb[..plen]);
                        }
                    }
                    crate::drbg::wipe(&mut fbuf);
                }
            }
            if plen == 0 {
                if crate::report::capturing() {
                    crate::kprintln!("[afrispot] ap refused from network: passphrase must be typed locally");
                    return;
                }
                crate::kprint!("passphrase for '{}' (it is not shown; Enter ends, Esc cancels): ", ssid);
                let Some(got) = crate::wifinet::read_secret(&mut pass) else {
                    crate::drbg::wipe(&mut pass);
                    return;
                };
                plen = got;
            }
            let pmk_res = crate::wlan::crypto::pmk_from_typed(&mut pass[..plen], ssid.as_bytes());
            crate::drbg::wipe(&mut pass);
            let Ok(pmk) = pmk_res else {
                crate::kprintln!("[afrispot] ap refused: WPA2 passphrase must be 8..=63 chars (or 64 hex)");
                return;
            };
            let mut gtk_raw = [0u8; 16];
            if crate::rng::fill_secret(&mut gtk_raw).is_err() {
                crate::drbg::wipe(&mut gtk_raw);
                crate::kprintln!("[afrispot] ap refused: RNG NoStrongSource");
                return;
            }
            let gtk = crate::wlan::crypto::Secret(gtk_raw);
            crate::drbg::wipe(&mut gtk_raw);
            let _ = afrispot_enable();
            match crate::iwm::start_ap(ch) {
                Ok(bssid) => {
                    // SAFETY: single-core kernel context.
                    unsafe {
                        if let Some(ref mut s) = *addr_of_mut!(AFRISPOT) {
                            if let Err(why) = s.ap.start(bssid, ssid.as_bytes(), ch, pmk, gtk) {
                                crate::iwm::stop_ap();
                                s.ap_hw_mode = false;
                                s.ap_fail_reason = why;
                                crate::kprintln!("[afrispot] ap failed ({}); failing closed to wired/VLAN router", why);
                                return;
                            }
                            s.ap_hw_mode = true;
                            s.ap_channel = ch;
                            s.last_beacon_ms = 0;
                            s.ap_fail_reason = "iwm MAC_TYPE_AP active (not yet tried on real hardware)";
                        }
                    }
                    crate::kprintln!("[afrispot] ap started '{}' ch={} wpa2-ccmp (not yet tried on real hardware)", ssid, ch);
                }
                Err(why) => {
                    drop(pmk);
                    drop(gtk);
                    // SAFETY: single-core kernel context.
                    unsafe {
                        if let Some(ref mut s) = *addr_of_mut!(AFRISPOT) {
                            s.ap.stop();
                            s.ap_hw_mode = false;
                            s.ap_channel = 0;
                            s.ap_fail_reason = why;
                        }
                    }
                    crate::kprintln!("[afrispot] ap '{}' failed closed to wired/VLAN router: {}", ssid, why);
                }
            }
        }
        "selftest" => afrispot_selftest(),
        _ => {
            crate::kprintln!("afrispot: usage: afrispot status|enable|disable|run|serve|ap <ssid> [1|6|11]|iot-allow <off|cidr>|selftest");
        }
    }
}

/// 1-click hotspot wrapper (`hotspot [on [ssid] [ch]|off|status]`, W17-D).
#[cfg(feature = "pc")]
pub fn hotspot_cmd(args: &str) {
    let trimmed = args.trim();
    let (sub, rest) = trimmed.split_once(' ').unwrap_or((trimmed, ""));
    let rest = rest.trim();
    match sub {
        "" | "status" => {
            afrispot_cmd("status");
        }
        "on" => {
            let ok = afrispot_enable();
            if ok && !rest.is_empty() {
                let mut ap_args = [0u8; 48];
                let rb = rest.as_bytes();
                let mut p = 0usize;
                for &b in b"ap " {
                    ap_args[p] = b;
                    p += 1;
                }
                let take = rb.len().min(ap_args.len() - p);
                ap_args[p..p + take].copy_from_slice(&rb[..take]);
                p += take;
                if let Ok(s) = core::str::from_utf8(&ap_args[..p]) {
                    afrispot_cmd(s);
                }
            }
            crate::kprintln!("[hotspot] active={}", afrispot_enabled());
        }
        "off" => {
            afrispot_disable();
            crate::kprintln!("[hotspot] active={}", afrispot_enabled());
        }
        _ => crate::kprintln!("usage: hotspot [on [ssid] [1|6|11]|off|status]"),
    }
}
