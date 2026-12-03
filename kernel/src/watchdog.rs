#![forbid(unsafe_code)]
#![allow(dead_code)]
//! Zero-alloc application hang watchdog and restart loop-breaker (`W18-A3`).
//!
//! Tracks ring-3 application liveness using pure atomic per-slot state inside fixed
//! arrays (no heap allocation, no spinlocks, usable directly from interrupt/preempt
//! context on PC). Blocking syscalls clear the clock on entry and refresh the beat
//! on wake so sleeping or event-waiting processes never trigger false positives.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

pub const MAX_SLOTS: usize = 12;
pub const MAX_HISTORY: usize = 8;
pub const DEFAULT_WARN_MS: u64 = 5_000;
pub const DEFAULT_KILL_MS: u64 = 12_000;
pub const LOOP_WINDOW_MS: u64 = 60_000;
pub const LOOP_MAX_HANGS: u32 = 3;
pub const SNOOZE_MS: u64 = 10_000;

static ENABLED: AtomicBool = AtomicBool::new(true);
static WARN_MS: AtomicU64 = AtomicU64::new(DEFAULT_WARN_MS);
static KILL_MS: AtomicU64 = AtomicU64::new(DEFAULT_KILL_MS);

static SLOT_ACTIVE: [AtomicBool; MAX_SLOTS] = [const { AtomicBool::new(false) }; MAX_SLOTS];
static SLOT_IS_GUI: [AtomicBool; MAX_SLOTS] = [const { AtomicBool::new(false) }; MAX_SLOTS];
static SLOT_AUTO_RESTART: [AtomicBool; MAX_SLOTS] = [const { AtomicBool::new(false) }; MAX_SLOTS];
static SLOT_BLOCKED: [AtomicBool; MAX_SLOTS] = [const { AtomicBool::new(false) }; MAX_SLOTS];
static SLOT_WARNED: [AtomicBool; MAX_SLOTS] = [const { AtomicBool::new(false) }; MAX_SLOTS];
static SLOT_LAST_BEAT_MS: [AtomicU64; MAX_SLOTS] = [const { AtomicU64::new(0) }; MAX_SLOTS];
static SLOT_SNOOZE_UNTIL_MS: [AtomicU64; MAX_SLOTS] = [const { AtomicU64::new(0) }; MAX_SLOTS];
static SLOT_NAME_W0: [AtomicU64; MAX_SLOTS] = [const { AtomicU64::new(0) }; MAX_SLOTS];
static SLOT_NAME_W1: [AtomicU64; MAX_SLOTS] = [const { AtomicU64::new(0) }; MAX_SLOTS];
static SLOT_NAME_W2: [AtomicU64; MAX_SLOTS] = [const { AtomicU64::new(0) }; MAX_SLOTS];
static SLOT_NAME_LEN: [AtomicU32; MAX_SLOTS] = [const { AtomicU32::new(0) }; MAX_SLOTS];

static HIST_W0: [AtomicU64; MAX_HISTORY] = [const { AtomicU64::new(0) }; MAX_HISTORY];
static HIST_W1: [AtomicU64; MAX_HISTORY] = [const { AtomicU64::new(0) }; MAX_HISTORY];
static HIST_W2: [AtomicU64; MAX_HISTORY] = [const { AtomicU64::new(0) }; MAX_HISTORY];
static HIST_LEN: [AtomicU32; MAX_HISTORY] = [const { AtomicU32::new(0) }; MAX_HISTORY];
static HIST_START_MS: [AtomicU64; MAX_HISTORY] = [const { AtomicU64::new(0) }; MAX_HISTORY];
static HIST_COUNT: [AtomicU32; MAX_HISTORY] = [const { AtomicU32::new(0) }; MAX_HISTORY];

static WARNINGS: AtomicU32 = AtomicU32::new(0);
static RECOVERIES: AtomicU32 = AtomicU32::new(0);
static LOOP_TRIPS: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Healthy,
    Warn {
        elapsed_ms: u64,
    },
    Kill {
        elapsed_ms: u64,
        restart: bool,
        loop_tripped: bool,
    },
}

fn pack_name(name: &[u8]) -> ([u64; 3], u32) {
    let mut b = [0u8; 24];
    let n = name.len().min(24);
    b[..n].copy_from_slice(&name[..n]);
    let w0 = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
    let w1 = u64::from_le_bytes([b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]);
    let w2 = u64::from_le_bytes([b[16], b[17], b[18], b[19], b[20], b[21], b[22], b[23]]);
    ([w0, w1, w2], n as u32)
}

fn unpack_name(words: [u64; 3], len: u32, out: &mut [u8; 24]) -> usize {
    let n = (len as usize).min(24);
    out[0..8].copy_from_slice(&words[0].to_le_bytes());
    out[8..16].copy_from_slice(&words[1].to_le_bytes());
    out[16..24].copy_from_slice(&words[2].to_le_bytes());
    n
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Acquire)
}

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Release);
}

pub fn thresholds() -> (u64, u64) {
    (WARN_MS.load(Ordering::Acquire), KILL_MS.load(Ordering::Acquire))
}

pub fn set_thresholds(warn_ms: u64, kill_ms: u64) -> bool {
    if warn_ms < 50 || kill_ms <= warn_ms {
        return false;
    }
    WARN_MS.store(warn_ms, Ordering::Release);
    KILL_MS.store(kill_ms, Ordering::Release);
    true
}

pub fn reset_history() {
    for i in 0..MAX_HISTORY {
        HIST_LEN[i].store(0, Ordering::Release);
        HIST_W0[i].store(0, Ordering::Release);
        HIST_W1[i].store(0, Ordering::Release);
        HIST_W2[i].store(0, Ordering::Release);
        HIST_START_MS[i].store(0, Ordering::Release);
        HIST_COUNT[i].store(0, Ordering::Release);
    }
}

pub fn stats() -> (u32, u32, u32) {
    (
        WARNINGS.load(Ordering::Acquire),
        RECOVERIES.load(Ordering::Acquire),
        LOOP_TRIPS.load(Ordering::Acquire),
    )
}

pub fn register(pid: usize, name: &[u8], is_gui: bool, auto_restart: bool, now_ms: u64) {
    if pid >= MAX_SLOTS {
        return;
    }
    let (w, n) = pack_name(name);
    SLOT_ACTIVE[pid].store(false, Ordering::Release);
    SLOT_NAME_W0[pid].store(w[0], Ordering::Release);
    SLOT_NAME_W1[pid].store(w[1], Ordering::Release);
    SLOT_NAME_W2[pid].store(w[2], Ordering::Release);
    SLOT_NAME_LEN[pid].store(n, Ordering::Release);
    SLOT_IS_GUI[pid].store(is_gui, Ordering::Release);
    SLOT_AUTO_RESTART[pid].store(auto_restart, Ordering::Release);
    SLOT_BLOCKED[pid].store(false, Ordering::Release);
    SLOT_WARNED[pid].store(false, Ordering::Release);
    SLOT_SNOOZE_UNTIL_MS[pid].store(0, Ordering::Release);
    SLOT_LAST_BEAT_MS[pid].store(now_ms, Ordering::Release);
    SLOT_ACTIVE[pid].store(true, Ordering::Release);
}

pub fn unregister(pid: usize) {
    if pid >= MAX_SLOTS {
        return;
    }
    SLOT_ACTIVE[pid].store(false, Ordering::Release);
    SLOT_BLOCKED[pid].store(false, Ordering::Release);
    SLOT_WARNED[pid].store(false, Ordering::Release);
}

pub fn beat(pid: usize, now_ms: u64) {
    if pid >= MAX_SLOTS || !SLOT_ACTIVE[pid].load(Ordering::Acquire) {
        return;
    }
    SLOT_LAST_BEAT_MS[pid].store(now_ms, Ordering::Release);
    SLOT_WARNED[pid].store(false, Ordering::Release);
}

pub fn set_blocked(pid: usize, blocked: bool, now_ms: u64) {
    if pid >= MAX_SLOTS || !SLOT_ACTIVE[pid].load(Ordering::Acquire) {
        return;
    }
    SLOT_BLOCKED[pid].store(blocked, Ordering::Release);
    if !blocked {
        SLOT_LAST_BEAT_MS[pid].store(now_ms, Ordering::Release);
    }
    SLOT_WARNED[pid].store(false, Ordering::Release);
}

#[inline]
pub fn is_monitored(pid: usize) -> bool {
    pid < MAX_SLOTS && SLOT_ACTIVE[pid].load(Ordering::Relaxed) && SLOT_IS_GUI[pid].load(Ordering::Relaxed)
}

pub fn credit_kernel_ms(pid: usize, delta_ms: u64) {
    if delta_ms > 0 && pid < MAX_SLOTS && SLOT_ACTIVE[pid].load(Ordering::Acquire) {
        SLOT_LAST_BEAT_MS[pid].fetch_add(delta_ms, Ordering::AcqRel);
    }
}

pub fn snooze(pid: usize, now_ms: u64) {
    if pid >= MAX_SLOTS || !SLOT_ACTIVE[pid].load(Ordering::Acquire) {
        return;
    }
    SLOT_LAST_BEAT_MS[pid].store(now_ms, Ordering::Release);
    SLOT_SNOOZE_UNTIL_MS[pid].store(now_ms.saturating_add(SNOOZE_MS), Ordering::Release);
    SLOT_WARNED[pid].store(false, Ordering::Release);
}

pub fn is_active(pid: usize) -> bool {
    pid < MAX_SLOTS && SLOT_ACTIVE[pid].load(Ordering::Acquire)
}

pub fn is_warned(pid: usize) -> bool {
    pid < MAX_SLOTS && SLOT_ACTIVE[pid].load(Ordering::Acquire) && SLOT_WARNED[pid].load(Ordering::Acquire)
}

pub fn is_blocked(pid: usize) -> bool {
    pid < MAX_SLOTS && SLOT_ACTIVE[pid].load(Ordering::Acquire) && SLOT_BLOCKED[pid].load(Ordering::Acquire)
}

pub fn last_beat_ms(pid: usize) -> u64 {
    if pid >= MAX_SLOTS {
        return 0;
    }
    SLOT_LAST_BEAT_MS[pid].load(Ordering::Acquire)
}

pub fn slot_name(pid: usize, out: &mut [u8; 24]) -> usize {
    if pid >= MAX_SLOTS {
        return 0;
    }
    let len = SLOT_NAME_LEN[pid].load(Ordering::Acquire);
    if len == 0 {
        return 0;
    }
    let words = [
        SLOT_NAME_W0[pid].load(Ordering::Acquire),
        SLOT_NAME_W1[pid].load(Ordering::Acquire),
        SLOT_NAME_W2[pid].load(Ordering::Acquire),
    ];
    unpack_name(words, len, out)
}

fn record_hang(words: [u64; 3], len: u32, now_ms: u64) -> bool {
    if len == 0 {
        return false;
    }
    let mut found = None;
    let mut free = None;
    let mut oldest_idx = 0usize;
    let mut oldest_ms = u64::MAX;

    for i in 0..MAX_HISTORY {
        let hlen = HIST_LEN[i].load(Ordering::Acquire);
        if hlen == 0 {
            if free.is_none() {
                free = Some(i);
            }
            continue;
        }
        if hlen == len
            && HIST_W0[i].load(Ordering::Acquire) == words[0]
            && HIST_W1[i].load(Ordering::Acquire) == words[1]
            && HIST_W2[i].load(Ordering::Acquire) == words[2]
        {
            found = Some(i);
            break;
        }
        let st = HIST_START_MS[i].load(Ordering::Acquire);
        if st < oldest_ms {
            oldest_ms = st;
            oldest_idx = i;
        }
    }

    let idx = found.or(free).unwrap_or(oldest_idx);
    let same_active = found.is_some()
        && now_ms.saturating_sub(HIST_START_MS[idx].load(Ordering::Acquire)) <= LOOP_WINDOW_MS;

    let count = if same_active {
        HIST_COUNT[idx].fetch_add(1, Ordering::AcqRel) + 1
    } else {
        HIST_W0[idx].store(words[0], Ordering::Release);
        HIST_W1[idx].store(words[1], Ordering::Release);
        HIST_W2[idx].store(words[2], Ordering::Release);
        HIST_LEN[idx].store(len, Ordering::Release);
        HIST_START_MS[idx].store(now_ms, Ordering::Release);
        HIST_COUNT[idx].store(1, Ordering::Release);
        1
    };

    if count >= LOOP_MAX_HANGS {
        if count == LOOP_MAX_HANGS {
            LOOP_TRIPS.fetch_add(1, Ordering::Relaxed);
        }
        true
    } else {
        false
    }
}

pub fn check_slice(pid: usize, now_ms: u64, manual_close_pending: bool) -> Action {
    if !ENABLED.load(Ordering::Acquire)
        || pid >= MAX_SLOTS
        || !SLOT_ACTIVE[pid].load(Ordering::Acquire)
        || !SLOT_IS_GUI[pid].load(Ordering::Acquire)
    {
        return Action::Healthy;
    }
    if SLOT_BLOCKED[pid].load(Ordering::Acquire) {
        return Action::Healthy;
    }
    let snooze_until = SLOT_SNOOZE_UNTIL_MS[pid].load(Ordering::Acquire);
    if now_ms < snooze_until {
        return Action::Healthy;
    }
    let last = SLOT_LAST_BEAT_MS[pid].load(Ordering::Acquire).max(snooze_until);
    let elapsed = now_ms.saturating_sub(last);
    let warn_ms = WARN_MS.load(Ordering::Acquire);
    let kill_ms = KILL_MS.load(Ordering::Acquire);

    if !manual_close_pending && elapsed >= kill_ms {
        let words = [
            SLOT_NAME_W0[pid].load(Ordering::Acquire),
            SLOT_NAME_W1[pid].load(Ordering::Acquire),
            SLOT_NAME_W2[pid].load(Ordering::Acquire),
        ];
        let len = SLOT_NAME_LEN[pid].load(Ordering::Acquire);
        let auto_restart = SLOT_AUTO_RESTART[pid].load(Ordering::Acquire);
        RECOVERIES.fetch_add(1, Ordering::Relaxed);
        let loop_tripped = record_hang(words, len, now_ms);
        let restart = auto_restart && !loop_tripped;
        unregister(pid);
        return Action::Kill {
            elapsed_ms: elapsed,
            restart,
            loop_tripped,
        };
    }

    if elapsed >= warn_ms && !SLOT_WARNED[pid].swap(true, Ordering::AcqRel) {
        WARNINGS.fetch_add(1, Ordering::Relaxed);
        return Action::Warn { elapsed_ms: elapsed };
    }

    Action::Healthy
}

pub fn selftest() -> bool {
    let saved_enabled = ENABLED.load(Ordering::Acquire);
    let saved_warn = WARN_MS.load(Ordering::Acquire);
    let saved_kill = KILL_MS.load(Ordering::Acquire);
    let saved_w = WARNINGS.load(Ordering::Acquire);
    let saved_r = RECOVERIES.load(Ordering::Acquire);
    let saved_l = LOOP_TRIPS.load(Ordering::Acquire);

    let slot = MAX_SLOTS - 1;
    let mut ok = true;
    ENABLED.store(true, Ordering::Release);
    reset_history();
    let _ = set_thresholds(200, 500);

    // 1. Blocked sleeper must produce 0 false warnings/kills over 20s, and unblocking refreshes beat.
    register(slot, b"wd-sleeper", true, true, 1_000);
    set_blocked(slot, true, 1_010);
    ok &= check_slice(slot, 21_000, false) == Action::Healthy;
    ok &= !is_warned(slot);
    set_blocked(slot, false, 21_000);
    ok &= check_slice(slot, 21_100, false) == Action::Healthy;

    // 2. Manual close request in flight prevents double-kill by watchdog.
    ok &= check_slice(slot, 21_250, true) == Action::Warn { elapsed_ms: 250 };
    ok &= check_slice(slot, 21_700, true) == Action::Healthy;
    unregister(slot);

    // 2b. Non-GUI headless compute processes are never flagged as hung UI apps.
    register(slot, b"compute-task", false, false, 22_000);
    ok &= !is_monitored(slot);
    ok &= check_slice(slot, 90_000, false) == Action::Healthy;
    unregister(slot);

    // 3. Warn -> Snooze -> Warn -> Kill 1 -> Restart -> Kill 2 -> Restart -> Kill 3 (loop-breaker trips).
    register(slot, b"wd-spin", true, true, 30_000);
    ok &= check_slice(slot, 30_250, false) == Action::Warn { elapsed_ms: 250 };
    ok &= check_slice(slot, 30_260, false) == Action::Healthy;
    snooze(slot, 30_260);
    ok &= check_slice(slot, 35_000, false) == Action::Healthy;
    ok &= check_slice(slot, 40_500, false) == Action::Warn { elapsed_ms: 240 };
    beat(slot, 41_000);
    ok &= check_slice(slot, 41_600, false)
        == Action::Kill { elapsed_ms: 600, restart: true, loop_tripped: false };

    register(slot, b"wd-spin", true, true, 42_000);
    ok &= check_slice(slot, 42_550, false)
        == Action::Kill { elapsed_ms: 550, restart: true, loop_tripped: false };

    register(slot, b"wd-spin", true, true, 43_000);
    ok &= check_slice(slot, 43_550, false)
        == Action::Kill { elapsed_ms: 550, restart: false, loop_tripped: true };

    unregister(slot);
    reset_history();
    WARN_MS.store(saved_warn, Ordering::Release);
    KILL_MS.store(saved_kill, Ordering::Release);
    ENABLED.store(saved_enabled, Ordering::Release);
    WARNINGS.store(saved_w, Ordering::Release);
    RECOVERIES.store(saved_r, Ordering::Release);
    LOOP_TRIPS.store(saved_l, Ordering::Release);
    ok
}
