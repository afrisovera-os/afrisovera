//! Processes on the PC: several ring-3 programs, each in its OWN address space, that can
//! reach each other only through an IPC endpoint they hold a capability for, and that take
//! turns on the CPU, by blocking in IPC, or by the local-APIC timer slicing them.
//!
//! The x86-64 twin of the ARM kernel's process.rs (Phase 0's finale), built the simplest
//! way the PC allows: switching process is swapping the saved trap frame (and CR3) before
//! the trap returns. Each slot owns a 16 KiB kernel stack from the shared heap
//! (`heap::alloc_stack`, the ARM kernel's one door for kernel stacks), and the TSS points
//! at the running process's stack, so its traps land on memory that is its own.
//!
//! Capabilities: a process names an endpoint by a small handle; the kernel looks the handle
//! up in THAT process's table and checks the right (SEND or RECV). No handle, no right, no
//! access: there is no ambient authority. An endpoint holds one message.

use crate::cpu::{TrapFrame, USER_CS, USER_DS};
use crate::{frame, mmu, user};
use core::arch::global_asm;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub const SYS_EXIT: u64 = 0;
pub const SYS_PRINT: u64 = 1;
pub const SYS_SEND: u64 = 3; // (handle, value) -> 0, or EPERM
pub const SYS_RECV: u64 = 4; // (handle) -> the value, or EPERM
pub const SYS_PREEMPTED: u64 = 5; // -> how many times the timer has sliced the caller
pub const SYS_GETPID: u64 = 8; // -> the caller's slot (the ARM number)
pub const SYS_PUTC: u64 = 11; // (char) -> 0: one character on the console (the ARM number)
pub const SYS_TIME: u64 = 12; // -> seconds since 1970 (CMOS clock)
pub const SYS_AI: u64 = 13; // (prompt, len, out, cap) -> reply length (the on-device responder)
pub const SYS_SPEAK: u64 = 14; // (text, len) -> 0 (Asili Voice, text form as on ARM)
pub const SYS_SLEEP: u64 = 15; // (ms) -> block ~ms on the TSC, returns the ms slept (the ARM number)
/// Call 79 `clock_monotonic` (AFR-0001 7.6): nanoseconds since boot, whole microseconds, never backwards; no handle
/// (CLOCK_PLAN; numbered after 77 and 78, which the Dira runtime branch adds)
pub const SYS_CLOCK_MONOTONIC: u64 = 79;
// The window calls (the shared tonga window manager, as the ARM kernel's EL0 apps use it);
// numbered 20.. because this PC ABI already gives 5 to SYS_PREEMPTED.
pub const SYS_WIN_CREATE: u64 = 20; // (w, h) -> window id
pub const SYS_WIN_FILL: u64 = 21; // (wid, x, y, w, h, colour)
pub const SYS_WIN_PRESENT: u64 = 22;
pub const SYS_WIN_TEXT: u64 = 23; // (wid, x, y, char, colour)
pub const SYS_WIN_GETKEY: u64 = 24; // -> the next key typed on the console (blocks)
// Process memory, AFR-0001 7.6 "v0.5: the Dira subset" (S1 of Dira M3): v1's numbers and v1's errors.
pub const SYS_VMO_CREATE: u64 = 32; // (size) -> a VMO handle; reserves the size against the caps
pub const SYS_VMO_MAP: u64 = 33; // (h, 0, len, READ|WRITE) -> its user address; takes, zeroes and maps the frames
pub const SYS_CHANNEL_WRITE: u64 = 17; // Daraja (AFR-0001 7.7): a bridge's call channel
pub const SYS_CHANNEL_READ: u64 = 18;
/// 24 is v1's wait_one, and the PC's v0 SYS_WIN_GETKEY: for a process spawned as a bridge (the flag set at spawn) it
/// is wait_one, for every other process WIN_GETKEY as before. A bridge has no v0 window calls (20 to 23 are E_NOSYS).
pub const SYS_WAIT_ONE: u64 = 24;
pub const SYS_FPROC_START: u64 = 53;
pub const SYS_FPROC_SET_TLS: u64 = 54;
pub const SYS_FPROC_KILL: u64 = 55;
pub const SYS_FPROC_MAP: u64 = 49; // Daraja (AFR-0001 7.7): the bridge's calls on its foreign process
pub const SYS_FPROC_UNMAP: u64 = 50;
pub const SYS_FPROC_READ: u64 = 51;
pub const SYS_FPROC_WRITE: u64 = 52;
pub const SYS_FPROC_PROTECT: u64 = 56;
pub const SYS_VMO_UNMAP: u64 = 34; // (addr, len) -> 0; gives the frames back and closes the handle
// The cell window, AFR-0001 7.6 (S2): v0.5 service calls on a CELL handle, the desk's owner API as Nia's calls use it.
pub const SYS_CELL_OPEN: u64 = 64; // (h, min_cols, min_rows) -> 0
pub const SYS_CELL_PUT: u64 = 65; // (h, col, row, ptr, len) -> cells written
pub const SYS_CELL_CURSOR: u64 = 66; // (h, col, row, shape) -> 0
pub const SYS_CELL_SIZE: u64 = 67; // (h) -> cols << 14 | rows
pub const SYS_CELL_EVENT: u64 = 68; // (h, timeout_ms; negative = no limit) -> an event, or 0
pub const SYS_CELL_PUT_TEXT: u64 = 69; // (h, col, row, ptr, len <= 1024) -> cells used; runs of UTF-8 in colour roles
/// The test rig only (fw_cfg opt/afrisovera/test-grants; EPERM otherwise): the kernel reads the caller's code page
/// raw, outside pc/uaccess.rs, for pc-userptr's AC test. SMAP must stop it even when the caller set RFLAGS.AC.
pub const SYS_TEST_RAWREAD: u64 = 127;
// the network (S3): one connection at a time, from a NET handle the kernel gave at spawn
pub const SYS_TCP_DIAL: u64 = 72; // (net h, IPv4 big-endian, port, timeout_ms) -> a CONN handle
pub const SYS_TCP_SEND: u64 = 73; // (conn h, ptr, len <= 512) -> bytes sent
pub const SYS_TCP_RECV: u64 = 74; // (conn h, ptr, cap, timeout_ms) -> bytes received; 0 = the peer closed
pub const SYS_TCP_CLOSE: u64 = 75; // (conn h, how: bit 0 = reset at once) -> 0
pub const SYS_DNS_A: u64 = 76; // (net h, name ptr, name len, timeout_ms) -> the IPv4 address, big-endian
pub const SYS_RANDOM_FILL: u64 = 77; // (random h, ptr, len 1..=256) -> 0; the DRBG's secret output, or E_NOSOURCE
pub const SYS_TIME_NOW: u64 = 78; // (time h, ptr to 16 bytes) -> 0; UTC seconds, nanoseconds, flags (bit 0: unset)
// AfriHost SC-8a (AFR-0001 7.9): ring-3 inbound server sockets and scoped read-only VFS
pub const SYS_TCP_LISTEN: u64 = 80; // (net h, port, backlog) -> listener h
pub const SYS_TCP_ACCEPT: u64 = 81; // (listener h, peer_out_ptr, timeout_ms) -> conn h
pub const SYS_UDP_BIND: u64 = 82; // (net h, port) -> udp h
pub const SYS_UDP_RECV_FROM: u64 = 83; // (udp h, buf_ptr, cap, addr_out_ptr, timeout_ms) -> bytes
pub const SYS_UDP_SEND_TO: u64 = 84; // (udp h, buf_ptr, len, addr_ptr) -> bytes
pub const SYS_VFS_STAT: u64 = 85; // (scope h, rel_ptr, rel_len, size_out_ptr) -> 0
pub const SYS_VFS_READ: u64 = 86; // (scope h, rel_ptr, rel_len, off, buf_ptr, cap) -> bytes
pub const SYS_LAN_RA_SEND: u64 = 87; // (net h, vlan_id, ra_ptr, ra_len) -> 0
pub const SYS_LAN_PD_GET: u64 = 88; // (net h, out_ptr) -> 0
pub const SYS_VFS_WRITE_AT: u64 = 89; // (scope h, rel_ptr, rel_len, off, buf_ptr, len) -> bytes
pub const SYS_VFS_DELETE: u64 = 90; // (scope h, rel_ptr, rel_len) -> 0
pub const SYS_VFS_LIST: u64 = 91; // (scope h, rel_ptr, rel_len, out_ptr, cap) -> bytes
pub const SYS_VFS_MKDIR: u64 = 92; // (scope h, rel_ptr, rel_len) -> 0
pub const SYS_VFS_RENAME: u64 = 93; // (scope h, old_ptr, old_len, new_ptr, new_len) -> 0
pub const SYS_DNS_MX: u64 = 94; // (net h, name_ptr, name_len, out_ptr, out_cap, timeout_ms) -> bytes
pub const SYS_AFRIGATE_CALL: u64 = 95; // (gate h, req_ptr, req_len, resp_ptr, resp_cap, timeout_ms) -> resp_len
pub const SYS_NET_LOCAL_IP: u64 = 96; // (net h, out_ptr) -> 0: [ip4, mask4, gw4, flags_u32]
pub const SYS_VFS_STATFS: u64 = 97; // (scope h, out_ptr) -> 0: [area_blocks: u64le, free_blocks: u64le]
pub const SYS_CELL_DRAW: u64 = 98; // (cell h, ptr, len) -> 0 or (len==0) logical content w|(h<<16)
pub const SYS_CELL_IMAGE: u64 = 99; // (cell h, id|(row<<16), w|(h<<16), ptr, len) -> 0 (len==0 frees id)
pub const SYS_APP_HEARTBEAT: u64 = 100; // () -> 0: application liveness heartbeat (W18-A3)
pub const SYS_YIELD: u64 = 101; // () -> 0: cooperative yield to next runnable process (W18-A3)

static LAST_WD_RESTART: AtomicBool = AtomicBool::new(false);
static LAST_WD_LOOP_TRIP: AtomicBool = AtomicBool::new(false);

#[inline]
fn wd_now_ms() -> u64 {
    crate::timer::monotonic_ns() / 1_000_000
}

#[inline(always)]
fn wd_beat(pid: usize) {
    if crate::watchdog::is_monitored(pid) {
        crate::watchdog::beat(pid, wd_now_ms());
    }
}

#[inline(always)]
fn wd_block(pid: usize, blocked: bool) {
    if crate::watchdog::is_monitored(pid) {
        crate::watchdog::set_blocked(pid, blocked, if blocked { 0 } else { wd_now_ms() });
    }
}

fn wd_set_name(slot: usize, name: &[u8], is_gui: bool, auto_restart: bool) {
    crate::watchdog::register(slot, name, is_gui, auto_restart, wd_now_ms());
}

/// v1's errors (AFR-0001 7.2), returned by the v0.5 calls only; the v0 calls keep EPERM.
pub(crate) const E_PERM: i64 = -1;
pub(crate) const E_BADHANDLE: i64 = -2;
pub(crate) const E_FAULT: i64 = -4;
pub(crate) const E_INVAL: i64 = -5;
pub(crate) const E_NOMEM: i64 = -6;
pub(crate) const E_WOULDBLOCK: i64 = -7;
pub(crate) const E_PEERCLOSED: i64 = -8;
pub(crate) const E_TOOBIG: i64 = -9;
const E_CANCELED: i64 = -10;
/// v0.5 (S4, for the architect's confirmation): no route on the local network (no address from the router, or the
/// next hop did not answer ARP), so a program can tell that from a silent server (E_PEERCLOSED).
const E_NOROUTE: i64 = -11;
/// No healthy strong entropy source: `random_fill` fails closed, its buffer untouched (AFR-0001 7.2, v0.5).
const E_NOSOURCE: i64 = -12;
pub(crate) const E_NOSYS: i64 = -3;
const E_NOENT: i64 = -32;
const E_NOTFILE: i64 = -33;
const E_NOTEMPTY: i64 = -36;
const E_NOSPC: i64 = -37;
const E_ROFS: i64 = -39;
const E_IO: i64 = -41;
/// A v1 result: the value, or the error as its negative number (AFR-0001 7.2).
fn res(r: Result<u64, i64>) -> u64 {
    match r {
        Ok(v) => v,
        Err(e) => err(e),
    }
}
fn err(e: i64) -> u64 {
    e as u64
}

/// v1 rights (AFR-0001 7.4) a VMO handle carries, and the protection bits of `vmo_map`.
pub(crate) const R_READ: u8 = 1 << 0;
pub(crate) const R_WRITE: u8 = 1 << 1;
pub(crate) const R_MAP: u8 = 1 << 3;
pub(crate) const R_EXECUTE: u8 = 1 << 2;
pub(crate) const R_SIGNAL: u8 = 1 << 6;
pub(crate) const R_WAIT: u8 = 1 << 7;
const PROT_READ: u64 = 1;
const PROT_WRITE: u64 = 2;
const PROT_EXECUTE: u64 = 4;

/// The map area (AFR-0001 7.6): 64 MiB, 1 GiB above code, data and stack. First fit, with one unmapped
/// guard page after every mapping.
pub const MAP_LO: u64 = mmu::USER_BASE + 0x4000_0000;
pub const MAP_HI: u64 = mmu::USER_BASE + 0x4400_0000;
/// The caps: 32 MiB of objects per process, 128 MiB for all of them together (in pages).
const VMO_PROC_PAGES: u32 = (32 << 20) / 4096;
const VMO_ALL_PAGES: usize = (128 << 20) / 4096;
/// Pages reserved by every process's objects together (the 128 MiB cap). Frames are taken from the frame pool only
/// at `vmo_map`, never from a static.
static VMO_RESERVED: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
/// Pages every process's memory objects have reserved (AFR-0011 V3: the file system's heap check counts them as
/// spoken for).
pub fn vmo_reserved_pages() -> usize {
    VMO_RESERVED.load(core::sync::atomic::Ordering::Relaxed)
}
/// The last `vmo_map` times, for pc-perf's budget rows: (KiB, microseconds) of the last 1 MiB and 16 MiB maps.
static VMO_BENCH_1M: AtomicU64 = AtomicU64::new(0);
static VMO_BENCH_16M: AtomicU64 = AtomicU64::new(0);
pub const EPERM: u64 = u64::MAX;

/// An edit session (`edit`): while on, every printable key SYS_WIN_GETKEY hands out is also
/// kept here, so the kernel can save what was typed when the editor exits.
pub static mut EDITING: bool = false;
pub static mut EDIT_BUF: [u8; 256] = [0; 256];
pub static mut EDIT_LEN: usize = 0;

pub const RIGHT_SEND: u8 = 1;
pub const RIGHT_RECV: u8 = 2;

/// A process's personality (AFR-0001 7.7, 7.8), fixed at spawn: whose system calls it makes. NATIVE is every program
/// before Daraja; its calls are the Mansa table above, by `int 0x80`. A foreign process's calls go to its bridge
/// (pc/foreign.rs) and never reach that table. 3 (Darwin x86-64) is reserved and refused.
pub const PERS_NATIVE: u8 = 0;
pub const PERS_LINUX_X86_64: u8 = 1;
pub const PERS_WINDOWS_X86_64: u8 = 2;
pub const PERS_DARWIN_X86_64: u8 = 3;

/// The process table's size, for tables kept per slot elsewhere (foreign.rs).
pub const SLOTS: usize = N;
const N: usize = 8; // widened from 5 to 8 for W14-3 AfriGate (compat/process.rs keeps 6-slot ps output when tail slots are Free)
/// Handles per process (AFR-0001 7.6 & 7.9: widened to 16 for SC-8b TLS + AfriDrive + dual listeners).
const N_CAPS: usize = 16;
/// Endpoints a capability can name (0..N_EP); each holds one message of its own.
pub const N_EP: usize = 4;
const CODE_VA: u64 = mmu::USER_BASE;
/// Ring-3 layout: code from USER_BASE (up to CODE_PAGES pages), the data page at DATA_VA,
/// and STACK_PAGES of stack ending at STACK_TOP.
const CODE_PAGES: usize = 16; // 64 KiB: the Nia interpreter is ~20 KiB
/// A program spawned with grants (Dira) may have up to 1024 KiB (256 pages) of code, below DATA_VA at +0x10_0000.
const CODE_PAGES_GRANTED: usize = 256;
/// Where `spawn_dira` maps a store file read-only for `dira file` (between the data page and the stack).
const FILE_VA: u64 = mmu::USER_BASE + 0x10_4000;
const FILE_MAX: usize = 16 * 1024;
const STACK_PAGES: usize = 16; // 64 KiB
const STACK_TOP: u64 = mmu::USER_BASE + 0x12_0000;
/// Every process has a data page at the same address; what it holds is private.
pub const DATA_VA: u64 = mmu::USER_BASE + 0x10_0000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Free,
    Runnable,
    BlockedSend,
    BlockedRecv,
    /// Daraja (AFR-0001 7.7): a foreign process made before its bridge's fproc_start
    Unstarted,
    /// Daraja: a foreign process waiting for its bridge's reply to a call
    InCall,
    /// Daraja: a bridge waiting in wait_one for its foreign process's next message
    WaitChan,
    /// AfriGate (W14-3): afri-httpd paused while an isolated worker cell runs
    WaitGate,
    Dead,
}

/// What a handle names (AFR-0001 7.6).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Endpoint,
    /// a memory object: its size in pages, where it is mapped (0 = not mapped), and whether it is parked in PageVault
    Vmo { pages: u32, va: u64, parked: bool },
    /// the desk's cell window, with the title the kernel gave it at spawn (never the process's own words)
    Cell { title: &'static [u8] },
    /// Daraja (AFR-0001 7.7): control of the foreign process in `slot`; only its bridge ever holds it
    Fproc { slot: usize },
    /// Daraja: the call channel of the foreign process in `slot` (the kernel is the other end)
    Chan { slot: usize },
    /// the network: outbound address classes plus explicit inbound TCP/UDP port permissions (AFR-0001 7.9)
    Net {
        classes: u8,
        listen_ports: [u16; 4],
        udp_port: u16,
        egress: crate::afriwall::EgressPolicy,
        multi: bool,
        lan_dhcp_ra: bool,
    },
    /// a TCP connection made by `tcp_dial`; `id` identifies the `S3` socket in `virtio.rs`
    Conn { id: u32, multi: bool },
    /// an inbound TCP listener socket bound via `tcp_listen`
    TcpListener { id: u32, port: u16 },
    /// an accepted inbound TCP server connection from `tcp_accept`
    SrvConn { id: u32 },
    /// an inbound UDP socket bound via `udp_bind`
    UdpSock {
        id: u32,
        port: u16,
        classes: u8,
        egress: crate::afriwall::EgressPolicy,
        lan_dhcp_ra: bool,
    },
    /// read-only scoped VFS handle (AfriHost SC-8a)
    VfsScope { scope: crate::vfs::ScopeKind },
    /// AfriGate isolated worker-cell dispatch (`SYS_AFRIGATE_CALL` = 95, `W14-3`)
    GateSpawn,
    /// the kernel DRBG's secret output, `random_fill` (AFR-0001 7.6, call 77); READ only
    Random,
    /// the real-time clock, `time_now` (call 78); READ only
    Time,
}

/// Whether a grant makes its holder's console text private (security-model.md section 12: media, sensors, a picked
/// file and the like). Every grant answers here, with no catch-all, so a new grant is a reviewed choice. None is
/// private yet: M1 (media) and S2 (sensors) switch theirs on, and their merge review checks they do.
fn grant_private(g: &Grant<'_>) -> bool {
    match g {
        Grant::Cell { .. } => false,
        Grant::Fproc { .. } => false,
        Grant::Chan { .. } => false,
        Grant::Bundle { .. } | Grant::BundleSplit { .. } | Grant::BundleVfs { .. } => false,
        Grant::Net { .. } | Grant::NetEgress { .. } | Grant::NetMulti { .. } | Grant::LanDhcpRa => false,
        Grant::VfsScope { scope } => matches!(
            scope,
            crate::vfs::ScopeKind::TlsKeys
                | crate::vfs::ScopeKind::Drive
                | crate::vfs::ScopeKind::DriveSync
                | crate::vfs::ScopeKind::Relay
                | crate::vfs::ScopeKind::Mail
                | crate::vfs::ScopeKind::MailKeys
                | crate::vfs::ScopeKind::ClusterKeys
                | crate::vfs::ScopeKind::ClusterKeysWrite
                | crate::vfs::ScopeKind::AppWork { .. }
        ),
        Grant::GateSpawn => false,
        Grant::Random => false,
        Grant::Time => false,
    }
}

/// A handle only kernel code makes, given at spawn (AFR-0001 7.6's spawn table). Nothing a process does adds to it.
#[derive(Clone, Copy)]
pub enum Grant<'a> {
    /// the cell window, titled `title`: "Dira (built-in)" for the `dira` command, "celltest3 (test)" for the test rig
    Cell { title: &'static [u8] },
    /// Daraja (AFR-0001 7.7): control of the foreign process in `slot` (READ, WRITE, MAP, EXECUTE, SIGNAL). Only
    /// spawn_pair gives it, and it makes the receiver a bridge for its whole life.
    Fproc { slot: usize },
    /// Daraja: the call channel of the foreign process in `slot` (READ, WRITE, WAIT)
    Chan { slot: usize },
    /// Daraja: the bundle, read-only in the receiver's map area: the 48-byte header (AFR-0001 7.7: magic DARAJA02,
    /// the archive's length, 16 fresh random bytes for AT_RANDOM, the mapped page count, 8 reserved bytes), then
    /// `bytes` (a cpio "newc" archive)
    Bundle { bytes: &'a [u8] },
    /// Daraja: two-piece bundle (`prefix` + `bytes`) mapped seamlessly without doubling kernel heap.
    BundleSplit { prefix: &'a [u8], bytes: &'a [u8] },
    /// Daraja: two-piece bundle (`prefix` + VFS file inode) streamed page-by-page without kernel heap copy.
    BundleVfs { prefix: &'a [u8], ino: u64, size: usize },
    /// the network: outbound classes plus inbound TCP/UDP port permissions (the test rig alone may add bit 3)
    Net { classes: u8, listen_ports: [u16; 4], udp_port: u16 },
    /// the network with an explicit AfriWall EgressPolicy (Offline, LanOnly, AllowlistCidrs, FullWan)
    NetEgress {
        classes: u8,
        listen_ports: [u16; 4],
        udp_port: u16,
        egress: crate::afriwall::EgressPolicy,
    },
    /// concurrent multi-socket S3 network capability (`SC-10b-net` / `AFR-0012`)
    NetMulti {
        classes: u8,
        listen_ports: [u16; 4],
        udp_port: u16,
        egress: crate::afriwall::EgressPolicy,
    },
    /// Narrow LAN DHCPv4 (67/68) and ICMPv6 RA capability (`AfriSpot SC-11b`, `AFR-0001` 7.9)
    LanDhcpRa,
    /// read-only confined VFS root (AfriHost SC-8a)
    VfsScope { scope: crate::vfs::ScopeKind },
    /// AfriGate isolated worker-cell dispatch (`SYS_AFRIGATE_CALL` = 95, `W14-3`)
    GateSpawn,
    /// random bytes for the process (call 77); Dira's TLS will need them
    Random,
    /// the wall-clock time (call 78); for a certificate's dates
    Time,
}

/// The bundle's header (AFR-0001 7.7, the architect's 48-byte layout of 15 Nov 2026):
/// 0..8 magic DARAJA02; 8..16 the archive's length (little-endian, from the bytes copied here, never from the archive);
/// 16..32 AT_RANDOM; 32..40 the mapped page count (from the frames mapped here); 40..48 reserved 0.
const BUNDLE_HDR: usize = 48;

/// The process that has the cell window open (one owner at a time, the desk's rule), so its end closes it.
static mut CELL_PID: Option<usize> = None;
/// Set if `wake_vmo_pages` fails on OOM during `cell_event` so `cell_event` stops the process cleanly.
static mut CELL_WAKE_OOM: bool = false;
/// The longest desk pass `preempt` ran with interrupts masked (us), for pc-cell3 (the architect's measure).
static TICK_MAX_US: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
struct Cap {
    valid: bool,
    kind: Kind,
    endpoint: usize,
    rights: u8,
}
const NO_CAP: Cap = Cap { valid: false, kind: Kind::Endpoint, endpoint: 0, rights: 0 };

#[derive(Clone, Copy)]
struct Proc {
    state: State,
    root: u64,
    frame: TrapFrame,
    caps: [Cap; N_CAPS],
    pending: u64, // a BlockedSend process's message
    wait_ep: usize, // the endpoint a BlockedSend/BlockedRecv process waits on
    slices: u64,  // timer interrupts taken while running
    vmo_pages: u32, // pages reserved by this process's memory objects (the 32 MiB cap)
    block: bool,    // the kernel wrote a start block in its data page (Dira, S4): stop records go there too
    personality: u8, // PERS_NATIVE, or a foreign personality (AFR-0001 7.7)
    fs_base: u64,    // a foreign process's FS and GS bases, saved and restored by the kernel on a switch
    gs_base: u64,
    /// Daraja: this process is a bridge, from its spawn to its end (set once, by the grants; the architect's term 1)
    bridge: bool,
    /// The private console (security-model.md section 12): a grant marked private (`grant_private`) was given at
    /// spawn, so its own console text (SYS_PRINT, SYS_PUTC, a Daraja program's output through its bridge) reaches
    /// the screen only. Set at spawn, never cleared.
    private: bool,
    line_putc: bool,
    wait_deadline_ns: u64,
    dialing_conn: u32,
    putc_len: u8,
    putc_buf: [u8; 96],
    /// ZL-1: background non-focused workload subject to the 30% cap while foreground processes are Runnable.
    bg_workload: bool,
}

const ZERO_FRAME: TrapFrame = TrapFrame {
    r15: 0, r14: 0, r13: 0, r12: 0, r11: 0, r10: 0, r9: 0, r8: 0, rdi: 0, rsi: 0, rbp: 0,
    rbx: 0, rdx: 0, rcx: 0, rax: 0, vector: 0, error: 0, rip: 0, cs: 0, rflags: 0, rsp: 0, ss: 0,
};
const FREE: Proc = Proc {
    state: State::Free, root: 0, frame: ZERO_FRAME, caps: [NO_CAP; N_CAPS], pending: 0, wait_ep: 0, slices: 0, vmo_pages: 0,
    personality: PERS_NATIVE, fs_base: 0, gs_base: 0, bridge: false, block: false, private: false, line_putc: false,
    wait_deadline_ns: 0, dialing_conn: 0, putc_len: 0, putc_buf: [0; 96], bg_workload: false,
};

/// One endpoint's single message slot.
#[derive(Clone, Copy)]
struct Endpoint {
    full: bool,
    value: u64,
}

static mut PROCS: [Proc; N] = [FREE; N];
/// The kernel stack of the process in each slot (its base; 0 = none). Every spawn takes a
/// new 16 KiB stack from the heap, as the ARM kernel's `process::spawn` does, so `stacks
/// served` counts spawns on both kernels. Since 13 Nov 2026 the PC gives each stack back
/// when its slot is cleared (`release_kstack`: `run_all`'s end and every failed spawn), so a
/// finished program leaves nothing behind. The ARM kernel does not yet; the performance
/// plan's S2 brings it to the same rule.
static mut KSTACKS: [usize; N] = [0; N];
const KSTACK_CANARY: u64 = 0x4B53_5441_434B_4341;

fn check_kstack_canary(slot: usize, tag: &str) {
    // SAFETY: single core, interrupts masked; KSTACKS[slot] is valid while allocated.
    let base = unsafe { (*core::ptr::addr_of!(KSTACKS))[slot] };
    if base != 0 {
        let top_word = (base as *const u8).wrapping_byte_add(0).cast::<u64>(); // c2: a heap address (kernel stack canary check, virtual)
        // SAFETY: `base` points to the 16 KiB heap-allocated KSTACK for `slot`.
        let got = unsafe { core::ptr::read_volatile(top_word) }; // uaccess: the kernel's own kstack canary
        if got != KSTACK_CANARY {
            crate::kprintln!("[proc] P{} KSTACK CANARY OVERFLOWED at {} (got={:#x})", slot, tag, got);
        }
    }
}

/// A new kernel stack for `slot`; a refusal is named on the console, as on ARM.
fn kstack_top(slot: usize) -> Option<u64> {
    // Every path clears a slot's entry before the slot is used again; a path that forgot would
    // leak the old stack here, so the suites (debug builds) stop on it.
    // SAFETY: single core; only touched from the kernel with interrupts masked.
    debug_assert_eq!(unsafe { (*core::ptr::addr_of!(KSTACKS))[slot] }, 0, "kernel stack of slot {} not released", slot);
    match crate::heap::alloc_stack() {
        Ok(p) => {
            // SAFETY: `p` is the base of a fresh 16 KiB heap-allocated kernel stack.
            unsafe {
                core::ptr::write_volatile(p.cast::<u64>(), KSTACK_CANARY); // uaccess: the kernel's own kstack canary
                (*core::ptr::addr_of_mut!(KSTACKS))[slot] = p as usize; // c2: a heap address (a kernel stack, virtual)
            }
            Some((p as usize + crate::heap::STACK_SIZE) as u64)
        }
        Err(why) => {
            crate::kprintln!("[proc] P{} NOT spawned: no kernel stack ({})", slot, why);
            None
        }
    }
}

/// Give `slot`'s kernel stack back to the heap (performance plan, 13 Nov 2026: every spawn took a fresh 16 KiB
/// stack and none was ever returned, so each finished program left 16 KiB behind for good; the perf suites
/// measured it as `mem.apps_rerun_growth_kib`). Only for a slot whose program can no longer run on it.
fn release_kstack(slot: usize) {
    check_kstack_canary(slot, "release_kstack");
    // SAFETY: single core, interrupts masked (as kstack_top); the slot's program is not running.
    let base = unsafe { core::mem::replace(&mut (*core::ptr::addr_of_mut!(KSTACKS))[slot], 0) };
    if base != 0 {
        if let Ok(layout) = core::alloc::Layout::from_size_align(crate::heap::STACK_SIZE, crate::heap::STACK_ALIGN) {
            // SAFETY: `base` came from heap::alloc_stack, which allocates exactly this layout from the global
            // allocator, and it is freed once (the slot's entry was cleared above).
            unsafe { alloc::alloc::dealloc(base as *mut u8, layout) }; // c2: a heap address (a kernel stack, virtual)
        }
    }
}

/// Point ring 3's next trap at `slot`'s own kernel stack.
fn use_kstack(slot: usize) {
    // SAFETY: as kstack_top.
    let base = unsafe { (*core::ptr::addr_of!(KSTACKS))[slot] };
    crate::cpu::set_rsp0(if base == 0 { 0 } else { (base + crate::heap::STACK_SIZE) as u64 });
}
static mut ENDPOINTS: [Endpoint; N_EP] = [Endpoint { full: false, value: 0 }; N_EP];
static mut CURRENT: usize = 0;
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// Timer interrupts that moved the CPU from one process to a different one.
pub static TIMER_SWITCHES: AtomicU64 = AtomicU64::new(0);
pub static REFUSALS: AtomicU64 = AtomicU64::new(0);
pub static FAULTS: AtomicU64 = AtomicU64::new(0);

pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

fn procs() -> &'static mut [Proc; N] {
    // SAFETY: single core; only touched from the kernel with interrupts masked (boot code
    // before `run_all`, trap handlers during it).
    unsafe { &mut *core::ptr::addr_of_mut!(PROCS) }
}

/// Load a program into a fresh address space: its code (read-only), a stack and a data
/// page, all private. `preemptible` lets the timer interrupt it in ring 3.
pub fn spawn(code: &[u8], caps: &[(usize, u8)], preemptible: bool) -> Option<usize> {
    spawn_with(code, caps, &[], preemptible)
}

/// `spawn`, plus handles only the kernel makes (`Grant`), placed after the endpoint capabilities. Only kernel code
/// builds the list: the `dira` command, and the test rig behind fw_cfg `opt/afrisovera/test-grants`.
pub fn spawn_with<'a>(code: &[u8], caps: &[(usize, u8)], grants: &[Grant<'a>], preemptible: bool) -> Option<usize> {
    spawn_as(code, caps, grants, preemptible, PERS_NATIVE, 0, 0, 0x202)
}

/// What the kernel hands Dira at spawn besides its handles (S4): the start block's mode and argument, and a store
/// file to map read-only.
pub struct Start<'a> {
    pub mode: u8,
    pub arg: &'a [u8],
    pub file: Option<&'a [u8]>,
    pub mask_persona: u8,
    pub mask_seed: u32,
}

/// The start block at the start of the data page (userland/dira/src/main.rs, `Block`, reads it).
const BLOCK_MAGIC: u32 = 0x4E50_5344; // "DSPN"
const BLOCK_STOP_TSC: u64 = DATA_VA + 24;
const BLOCK_STOP_KIND: u64 = DATA_VA + 32;
const STOP_CLOSE: u32 = 1;
const STOP_CTRLC: u32 = 2;

/// Fill the start block in the data frame `d` (1:1 mapped, not yet visible to ring 3).
fn write_block(d: usize, st: &Start, cell_h: u8, net_h: u8, rand_h: u8, time_h: u8, file_len: u32) {
    let mut b = [0u8; 64 + 512];
    b[0..4].copy_from_slice(&BLOCK_MAGIC.to_le_bytes());
    b[4] = st.mode;
    b[5] = cell_h;
    b[6] = net_h;
    b[7] = rand_h;
    let n = st.arg.len().min(512);
    b[8..12].copy_from_slice(&(n as u32).to_le_bytes());
    b[12..16].copy_from_slice(&file_len.to_le_bytes());
    b[16..24].copy_from_slice(&crate::timer::hz().to_le_bytes());
    b[36] = time_h;
    b[37] = st.mask_persona;
    b[38..42].copy_from_slice(&st.mask_seed.to_le_bytes());
    b[64..64 + n].copy_from_slice(&st.arg[..n]);
    // SAFETY: a fresh, zeroed data frame of 4 KiB, 1:1 mapped; the block is 576 bytes.
    unsafe { core::ptr::copy_nonoverlapping(b.as_ptr(), crate::mem::virt_of(d as u64), b.len()) }; // uaccess: a fresh frame by its 1:1 address
}


/// `spawn_with` with a personality (AFR-0001 7.7). A foreign process is given no capabilities and no grants at all
/// (a request for either is refused, nothing made), starts with `fs`/`gs` as its FS and GS bases, and with TF from
/// `rflags` if set (every other flag is the kernel's: IF as `preemptible` says). A reserved or unknown personality is
/// refused.
pub fn spawn_as(
    code: &[u8],
    caps: &[(usize, u8)],
    grants: &[Grant<'_>],
    preemptible: bool,
    personality: u8,
    fs: u64,
    gs: u64,
    rflags: u64,
) -> Option<usize> {
    spawn_full(code, caps, grants, preemptible, personality, fs, gs, rflags, None)
}

/// `spawn_as`, plus the start block only kernel code makes for Dira (S4): native only, refused before anything is
/// made for a foreign personality, like caps and grants.
#[allow(clippy::too_many_arguments)]
fn spawn_full(
    code: &[u8],
    caps: &[(usize, u8)],
    grants: &[Grant<'_>],
    preemptible: bool,
    personality: u8,
    fs: u64,
    gs: u64,
    rflags: u64,
    start: Option<&Start>,
) -> Option<usize> {
    if personality != PERS_NATIVE
        && personality != PERS_LINUX_X86_64
        && personality != PERS_WINDOWS_X86_64
        && personality != PERS_DARWIN_X86_64
    {
        crate::kprintln!("[daraja] NOT spawned: personality {} is reserved or unknown (AFR-0001 7.7)", personality);
        return None;
    }
    if personality != PERS_NATIVE && (!caps.is_empty() || !grants.is_empty()) {
        crate::kprintln!(
            "[daraja] NOT spawned: a foreign process holds no handles (AFR-0001 7.7), {} asked",
            caps.len() + grants.len()
        );
        return None;
    }
    if personality != PERS_NATIVE && start.is_some() {
        crate::kprintln!("[daraja] NOT spawned: a foreign process is given no start block (AFR-0001 7.7)");
        return None;
    }
    let slot = procs().iter().position(|p| p.state == State::Free)?;
    kstack_top(slot)?;
    let Some(root) = mmu::new_space() else {
        release_kstack(slot);
        return None;
    };
    // code: as many read-only pages as the program needs (filled with int3 past its end)
    let cap = if grants.is_empty() { CODE_PAGES } else { CODE_PAGES_GRANTED };
    let pages = code.len().div_ceil(4096).clamp(1, cap);
    let too_long = start.is_some_and(|st| st.arg.len() > 512 || st.file.is_some_and(|f| f.len() > FILE_MAX));
    if code.len() > cap * 4096 || too_long {
        crate::kprintln!(
            "[proc] P{} NOT spawned: program is {} bytes, more than {} KiB (or its start data is too long)",
            slot,
            code.len(),
            cap * 4
        );
        mmu::free_space(root);
        release_kstack(slot);
        return None;
    }
    let mut ok = true;
    for i in 0..pages {
        let Some(c) = frame::alloc() else { ok = false; break };
        let part = &code[(i * 4096).min(code.len())..((i + 1) * 4096).min(code.len())];
        // SAFETY: a fresh frame, 1:1 mapped, not yet visible to any ring-3 program.
        unsafe {
            core::ptr::write_bytes(crate::mem::virt_of(c as u64), 0xCC, 4096); // uaccess: a fresh frame by its 1:1 address
            core::ptr::copy_nonoverlapping(part.as_ptr(), crate::mem::virt_of(c as u64), part.len()); // uaccess: a fresh frame by its 1:1 address
        }
        ok &= mmu::map_user_in(root, CODE_VA + (i * 4096) as u64, c as u64, false);
    }
    for i in 0..STACK_PAGES {
        match frame::alloc() {
            Some(st) => ok &= mmu::map_user_in(root, STACK_TOP - ((i + 1) * 4096) as u64, st as u64, true),
            None => ok = false,
        }
    }
    let mut data = 0;
    match frame::alloc() {
        Some(d) => {
            data = d;
            ok &= mmu::map_user_in(root, DATA_VA, d as u64, true);
        }
        None => ok = false,
    }
    // `dira file`: the store file's bytes, read-only and never executable, at FILE_VA
    if let Some(f) = start.and_then(|st| st.file) {
        for i in 0..f.len().div_ceil(4096) {
            let Some(fr) = frame::alloc() else { ok = false; break };
            let part = &f[i * 4096..((i + 1) * 4096).min(f.len())];
            // SAFETY: a fresh frame (zeroed by frame::alloc), 1:1 mapped, not yet visible to ring 3.
            unsafe { core::ptr::copy_nonoverlapping(part.as_ptr(), crate::mem::virt_of(fr as u64), part.len()) }; // uaccess: a fresh frame by its 1:1 address
            ok &= mmu::map_user_ro_nx_in(root, FILE_VA + (i * 4096) as u64, fr as u64);
        }
    }
    if !ok {
        // a frame or table refused: give back what this space already took
        mmu::free_space(root);
        release_kstack(slot);
        return None;
    }
    let p = &mut procs()[slot];
    *p = FREE;
    p.root = root;
    for (h, &(endpoint, rights)) in caps.iter().enumerate().take(N_CAPS) {
        // a capability for an endpoint that does not exist is left empty (its use is refused)
        if endpoint < N_EP {
            p.caps[h] = Cap { valid: true, kind: Kind::Endpoint, endpoint, rights };
        }
    }
    let mut granted = true;
    for g in grants {
        p.private |= grant_private(g);
        if let Some(h) = p.caps.iter().position(|c| !c.valid) {
            p.caps[h] = match *g {
                Grant::Cell { title } => {
                    Cap { valid: true, kind: Kind::Cell { title }, endpoint: 0, rights: R_READ | R_WRITE | R_WAIT }
                }
                Grant::Fproc { slot } => {
                    p.bridge = true; // fixed here, at spawn, for the process's whole life (the architect's term 1)
                    let r = R_READ | R_WRITE | R_MAP | R_EXECUTE | R_SIGNAL;
                    Cap { valid: true, kind: Kind::Fproc { slot }, endpoint: 0, rights: r }
                }
                Grant::Chan { slot } => {
                    p.bridge = true;
                    Cap { valid: true, kind: Kind::Chan { slot }, endpoint: 0, rights: R_READ | R_WRITE | R_WAIT }
                }
                Grant::Bundle { bytes } => match map_bundle_parts(root, &[], bytes) {
                    Some(pages) => {
                        p.vmo_pages += pages;
                        Cap { valid: true, kind: Kind::Vmo { pages, va: MAP_LO, parked: false }, endpoint: 0, rights: R_READ | R_MAP }
                    }
                    None => {
                        granted = false;
                        NO_CAP
                    }
                },
                Grant::BundleSplit { prefix, bytes } => match map_bundle_parts(root, prefix, bytes) {
                    Some(pages) => {
                        p.vmo_pages += pages;
                        Cap { valid: true, kind: Kind::Vmo { pages, va: MAP_LO, parked: false }, endpoint: 0, rights: R_READ | R_MAP }
                    }
                    None => {
                        granted = false;
                        NO_CAP
                    }
                },
                Grant::BundleVfs { prefix, ino, size } => match map_bundle_vfs(root, prefix, ino, size) {
                    Some(pages) => {
                        p.vmo_pages += pages;
                        Cap { valid: true, kind: Kind::Vmo { pages, va: MAP_LO, parked: false }, endpoint: 0, rights: R_READ | R_MAP }
                    }
                    None => {
                        granted = false;
                        NO_CAP
                    }
                },
                Grant::Net { classes, listen_ports, udp_port } => {
                    let egress = if classes == 0 {
                        crate::afriwall::EgressPolicy::Offline
                    } else if (classes & !0b0110) == 0 {
                        crate::afriwall::EgressPolicy::LanOnly
                    } else {
                        crate::afriwall::EgressPolicy::FullWan
                    };
                    Cap {
                        valid: true,
                        kind: Kind::Net { classes, listen_ports, udp_port, egress, multi: false, lan_dhcp_ra: false },
                        endpoint: 0,
                        rights: R_READ | R_WRITE | R_WAIT,
                    }
                }
                Grant::NetEgress { classes, listen_ports, udp_port, egress } => {
                    Cap {
                        valid: true,
                        kind: Kind::Net { classes, listen_ports, udp_port, egress, multi: false, lan_dhcp_ra: false },
                        endpoint: 0,
                        rights: R_READ | R_WRITE | R_WAIT,
                    }
                }
                Grant::NetMulti { classes, listen_ports, udp_port, egress } => {
                    Cap {
                        valid: true,
                        kind: Kind::Net { classes, listen_ports, udp_port, egress, multi: true, lan_dhcp_ra: false },
                        endpoint: 0,
                        rights: R_READ | R_WRITE | R_WAIT,
                    }
                }
                Grant::LanDhcpRa => {
                    p.line_putc = true;
                    Cap {
                        valid: true,
                        kind: Kind::Net {
                            classes: 0,
                            listen_ports: [0, 0, 0, 0],
                            udp_port: 67,
                            egress: crate::afriwall::EgressPolicy::Offline,
                            multi: false,
                            lan_dhcp_ra: true,
                        },
                        endpoint: 0,
                        rights: R_READ | R_WRITE | R_WAIT,
                    }
                }
                Grant::VfsScope { scope } => {
                    p.line_putc = true;
                    let rights = match scope {
                        crate::vfs::ScopeKind::Drive
                        | crate::vfs::ScopeKind::DriveSync
                        | crate::vfs::ScopeKind::AcmeWrite
                        | crate::vfs::ScopeKind::Relay
                        | crate::vfs::ScopeKind::Mail
                        | crate::vfs::ScopeKind::ClusterKeysWrite
                        | crate::vfs::ScopeKind::AppWork { .. } => R_READ | R_WRITE,
                        _ => R_READ,
                    };
                    Cap { valid: true, kind: Kind::VfsScope { scope }, endpoint: 0, rights }
                }
                Grant::GateSpawn => Cap { valid: true, kind: Kind::GateSpawn, endpoint: 0, rights: R_EXECUTE },
                Grant::Random => Cap { valid: true, kind: Kind::Random, endpoint: 0, rights: R_READ },
                Grant::Time => Cap { valid: true, kind: Kind::Time, endpoint: 0, rights: R_READ },
            };
        } else {
            granted = false;
        }
    }
    if !granted {
        crate::kprintln!("[proc] NOT spawned: a grant could not be given (reason above), nothing kept");
        // a grant could not be given (no handle slot, no frames, no secret random bytes): nothing half made
        let pages = p.vmo_pages;
        VMO_RESERVED.fetch_sub(pages as usize, Ordering::Relaxed);
        *p = FREE;
        mmu::free_space(root);
        release_kstack(slot);
        return None;
    }
    if let Some(st) = start {
        // the handles Dira holds, by their place in its table (the grants fill the first free slots, in order)
        let cell_h = p.caps.iter().position(|c| c.valid && matches!(c.kind, Kind::Cell { .. })).map_or(0xFF, |h| h as u8);
        let net_h = p.caps.iter().position(|c| c.valid && matches!(c.kind, Kind::Net { .. })).map_or(0xFF, |h| h as u8);
        let rand_h = p.caps.iter().position(|c| c.valid && matches!(c.kind, Kind::Random)).map_or(0xFF, |h| h as u8);
        let time_h = p.caps.iter().position(|c| c.valid && matches!(c.kind, Kind::Time)).map_or(0xFF, |h| h as u8);
        let file_len = st.file.map_or(u32::MAX, |f| f.len() as u32);
        write_block(data, st, cell_h, net_h, rand_h, time_h, file_len);
        p.block = true;
    }
    p.frame = ZERO_FRAME;
    p.frame.rip = CODE_VA;
    p.frame.cs = USER_CS;
    // only TF may come from the caller (the selftest's single-step case); IOPL, NT, AC or VM here would reach ring 3
    // through iretq (IOPL 3 would open every I/O port), so the function masks them, not each caller
    p.frame.rflags = (rflags & 0x100) | if preemptible { 0x202 } else { 0x2 };
    p.personality = personality;
    p.fs_base = fs;
    p.gs_base = gs;
    p.frame.rsp = STACK_TOP;
    p.frame.ss = USER_DS;
    p.state = State::Runnable;
    let mut wd_name: &[u8] = if start.is_some() { b"dira" } else { b"ring3-task" };
    let mut wd_gui = false;
    for g in grants {
        if let Grant::Cell { title } = g {
            wd_name = title;
            wd_gui = true;
            break;
        }
    }
    if wd_gui || start.is_some() {
        crate::watchdog::register(slot, wd_name, true, false, wd_now_ms());
    } else {
        crate::watchdog::unregister(slot);
    }
    Some(slot)
}

/// Map a bundle (48-byte `DARAJA02` header + `data_len` archive bytes filled via `fill_chunk`)
/// read-only and never executable at `MAP_LO`. Returns page count or `None` (nothing left mapped or reserved).
fn map_bundle_core<F>(root: u64, data_len: usize, mut fill_chunk: F) -> Option<u32>
where
    F: FnMut(usize, &mut [u8]) -> bool,
{
    let total = BUNDLE_HDR.checked_add(data_len)?;
    let pages = u32::try_from(total.div_ceil(4096)).ok()?;
    if pages > VMO_PROC_PAGES || !mmu::nx() {
        crate::kprintln!("[daraja] bundle NOT given: {} pages, or no NX on this CPU", pages);
        return None;
    }
    if VMO_RESERVED.load(Ordering::Relaxed) + pages as usize > VMO_ALL_PAGES {
        crate::kprintln!("[daraja] bundle NOT given: the total memory cap is reached");
        return None;
    }
    let mut hdr = [0u8; BUNDLE_HDR];
    hdr[0..8].copy_from_slice(b"DARAJA02");
    hdr[8..16].copy_from_slice(&(data_len as u64).to_le_bytes()); // total bytes mapped below
    hdr[32..40].copy_from_slice(&(pages as u64).to_le_bytes()); // mapped frames below (all or none)
    if crate::rng::fill_secret(&mut hdr[16..32]).is_err() {
        // fail closed: no counted entropy on this machine (no RDSEED or RDRAND, no TPM), so no AT_RANDOM, no bridge
        crate::kprintln!("[daraja] bundle NOT given: no secret random bytes on this machine (fail closed)");
        return None;
    }
    for i in 0..pages as usize {
        let ok = match frame::alloc() {
            Some(fr) => {
                // SAFETY: a fresh frame, 1:1 mapped, not yet in any ring-3 space.
                let dst = unsafe { core::slice::from_raw_parts_mut(crate::mem::virt_of(fr as u64), 4096) }; // uaccess: a fresh frame by its 1:1 address
                dst.fill(0);
                let page_base = i * 4096;
                let mut off_in_page = 0usize;
                if page_base < BUNDLE_HDR {
                    let n = (BUNDLE_HDR - page_base).min(4096);
                    dst[..n].copy_from_slice(&hdr[page_base..page_base + n]);
                    off_in_page = n;
                }
                let data_pos = (page_base + off_in_page).saturating_sub(BUNDLE_HDR);
                let filled = if off_in_page < 4096 && data_pos < data_len {
                    let want = (4096 - off_in_page).min(data_len - data_pos);
                    fill_chunk(data_pos, &mut dst[off_in_page..off_in_page + want])
                } else {
                    true
                };
                if filled && mmu::map_user_prot_in(root, MAP_LO + page_base as u64, fr as u64, false, false) {
                    true
                } else {
                    crate::drbg::wipe(dst);
                    frame::free(fr);
                    false
                }
            }
            None => false,
        };
        if !ok {
            for j in 0..i {
                if let Some(fr) = mmu::unmap_user_in(root, MAP_LO + (j * 4096) as u64) {
                    frame::free(fr as usize);
                }
            }
            return None;
        }
    }
    VMO_RESERVED.fetch_add(pages as usize, Ordering::Relaxed);
    Some(pages)
}

fn map_bundle_parts(root: u64, prefix: &[u8], bytes: &[u8]) -> Option<u32> {
    let data_len = prefix.len().checked_add(bytes.len())?;
    map_bundle_core(root, data_len, |mut pos, dst| {
        let mut out_off = 0usize;
        if pos < prefix.len() {
            let n = (prefix.len() - pos).min(dst.len());
            dst[..n].copy_from_slice(&prefix[pos..pos + n]);
            pos += n;
            out_off += n;
        }
        if out_off < dst.len() {
            let b_off = pos - prefix.len();
            let n = (dst.len() - out_off).min(bytes.len().saturating_sub(b_off));
            dst[out_off..out_off + n].copy_from_slice(&bytes[b_off..b_off + n]);
            out_off += n;
        }
        out_off == dst.len()
    })
}

fn map_bundle_vfs(root: u64, prefix: &[u8], ino: u64, size: usize) -> Option<u32> {
    let data_len = prefix.len().checked_add(size)?;
    map_bundle_core(root, data_len, |mut pos, dst| {
        let mut out_off = 0usize;
        if pos < prefix.len() {
            let n = (prefix.len() - pos).min(dst.len());
            dst[..n].copy_from_slice(&prefix[pos..pos + n]);
            pos += n;
            out_off += n;
        }
        while out_off < dst.len() {
            let file_off = (pos - prefix.len()) as u64;
            let got = match on_vfs(|| crate::vfs::read_v1_ino_at(ino, file_off, &mut dst[out_off..])) {
                Ok(g) if g > 0 => g,
                _ => return false,
            };
            pos += got;
            out_off += got;
        }
        true
    })
}

/// Daraja (AFR-0001 7.7): the foreign process in a new, empty address space (no code, no stack, not runnable until
/// its bridge calls fproc_start), then its bridge `bridge_code`, a native program given FPROC (0), CHAN (1),
/// Bundle (2), TIME (3) and RANDOM (4). Returns (bridge slot, foreign slot), or None with nothing left behind.
pub fn spawn_pair(bridge_code: &[u8], personality: u8, bundle: &[u8]) -> Option<(usize, usize)> {
    spawn_pair_parts(bridge_code, personality, &[], bundle, None)
}

/// Spawn a confined `(bridge, foreign)` pair from a split `prefix + bundle` slice stream.
pub fn spawn_pair_parts(
    bridge_code: &[u8],
    personality: u8,
    prefix: &[u8],
    bundle: &[u8],
    app_work: Option<crate::vfs::ScopeKind>,
) -> Option<(usize, usize)> {
    spawn_pair_bundle(bridge_code, personality, Grant::BundleSplit { prefix, bytes: bundle }, app_work)
}

fn spawn_pair_bundle(
    bridge_code: &[u8],
    personality: u8,
    bundle_grant: Grant<'_>,
    app_work: Option<crate::vfs::ScopeKind>,
) -> Option<(usize, usize)> {
    if (personality != PERS_LINUX_X86_64
        && personality != PERS_WINDOWS_X86_64
        && personality != PERS_DARWIN_X86_64)
        || !mmu::nx()
    {
        crate::kprintln!("[daraja] pair NOT spawned: personality {} or no NX on this CPU", personality);
        return None;
    }
    if let Some(crate::vfs::ScopeKind::AppWork { app, app_len }) = app_work {
        if !crate::vfs::valid_app_name(&app[..(app_len as usize).min(32)]) {
            return None;
        }
    } else if app_work.is_some() {
        return None;
    }
    let fs = procs().iter().position(|p| p.state == State::Free)?;
    kstack_top(fs)?;
    let Some(froot) = mmu::new_space() else {
        release_kstack(fs);
        return None;
    };
    {
        let p = &mut procs()[fs];
        *p = FREE;
        p.root = froot;
        p.personality = personality;
        p.state = State::Unstarted; // claims the slot, so the bridge's spawn takes another
    }
    let mut grants = [
        Grant::Fproc { slot: fs },
        Grant::Chan { slot: fs },
        bundle_grant,
        Grant::Time,
        Grant::Random,
        Grant::GateSpawn, // placeholder overwritten when app_work is Some
    ];
    let ng = if let Some(scope) = app_work {
        grants[5] = Grant::VfsScope { scope };
        6
    } else {
        5
    };
    let Some(b) = spawn_with(bridge_code, &[], &grants[..ng], true) else {
        procs()[fs] = FREE;
        mmu::free_space(froot);
        release_kstack(fs);
        return None;
    };
    crate::foreign::pair_begin(b, fs);
    crate::kprintln!("[daraja] P{} personality {} with its bridge P{}", fs, personality, b);
    Some((b, fs))
}

/// Run every spawned process until all have exited (or none can run). Returns the number
/// that ended by exit; a fault or a deadlock is reported in the log.
pub fn run_all() -> u64 {
    LAST_WD_RESTART.store(false, Ordering::Release);
    LAST_WD_LOOP_TRIP.store(false, Ordering::Release);
    // SAFETY: single core, before entering ring 3.
    unsafe {
        SCHED_WINDOW_TICKS = 0;
        SCHED_BG_TICKS = 0;
        SCHED_FG_TICKS = 0;
        HAS_BG_WORKLOAD = procs().iter().any(|p| p.state != State::Free && p.bg_workload);
    }
    let Some(first) = next_runnable(N - 1) else { return 0 };
    // The way back from ring 3 (user::back_to_kernel, from a trap) leaves interrupts masked, and the console reads
    // COM1 only through its interrupt: the caller's state is put back at the end, or the shell stops hearing its
    // keys (pc-cell3 on the cloud runner, 14 Nov: celltest3 returned to a deaf shell). Callers that mask and unmask around
    // run_all themselves (compat/process.rs) are unchanged by this.
    let was_on = crate::cpu::interrupts_on();
    crate::cpu::cli();
    // SAFETY: single core, interrupts masked; the scheduler state is ours until ring 3 runs.
    unsafe { CURRENT = first };
    ACTIVE.store(true, Ordering::Relaxed);
    mmu::switch_to(procs()[first].root);
    use_kstack(first);
    tls_load(first);
    wd_beat(first);
    let start = procs()[first].frame;
    let rc = user::enter_frame(&start);
    tls_clear();
    crate::cpu::set_rsp0(0);
    ACTIVE.store(false, Ordering::Relaxed);
    mmu::switch_to(mmu::root());
    // a process that still had the window when the run ended (a deadlock, a refusal): it closes now
    // SAFETY: single core, interrupts masked.
    if let Some(pid) = unsafe { CELL_PID } {
        cell_ended(pid);
    }
    // and processes that still held S3 or server sockets: reset them now
    for slot in 0..N {
        if procs()[slot].state != State::Free {
            conn_ended(slot);
            srv_ended(slot);
        }
    }
    for (slot, p) in procs().iter_mut().enumerate() {
        crate::watchdog::unregister(slot);
        vault_purge_pid(slot as u16);
        if p.state != State::Free {
            // a reaped foreign slot (Daraja, proc::reap) has root 0: free_space returns at once and its vmo_pages is
            // already 0, so nothing is freed or subtracted twice. Keep free_space's root == 0 guard for this.
            mmu::free_space(p.root); // its pages, mapped objects included, and page tables back to the frame pool
            VMO_RESERVED.fetch_sub(p.vmo_pages as usize, Ordering::Relaxed); // and its objects' reservation
        }
        *p = FREE;
        release_kstack(slot); // and its kernel stack back to the heap
        crate::foreign::forget(slot); // Daraja: its foreign-memory table and the pair
    }
    // SAFETY: single core, after all slots are freed in run_all().
    unsafe {
        *core::ptr::addr_of_mut!(DEFERRED_KSTACK) = usize::MAX;
        if let Some(mut job) = (*core::ptr::addr_of_mut!(GATE_JOB)).take() {
            crate::drbg::wipe(&mut job.stdout_buf);
            crate::drbg::wipe(&mut job.out_prefix);
            crate::drbg::wipe(&mut job.diag_buf);
            crate::drbg::wipe(&mut job.out2_buf);
        }
    }
    vault_drop_if_empty();
    // SAFETY: single core, after run_all cleanup.
    unsafe { HAS_BG_WORKLOAD = false };
    if was_on {
        crate::cpu::sti();
    }
    rc
}

// ------------------------------------------------------ process memory (AFR-0001 7.6, S1) --

/// Pages counted on the foreign process whose bridge is `pid` (0 if `pid` is not a bridge).
fn partner_pages(pid: usize) -> u32 {
    crate::foreign::partner(pid).map_or(0, |s| procs()[s].vmo_pages)
}

/// Daraja: the foreign slot behind handle `h` of process `pid`, if that handle is an FPROC with all of `need`, and the
/// foreign process is still there.
pub(crate) fn fproc_of(pid: usize, h: u64, need: u8) -> Result<usize, i64> {
    let c = procs()[pid].caps.get(h as usize).copied().filter(|c| c.valid).ok_or(E_BADHANDLE)?;
    let Kind::Fproc { slot } = c.kind else { return Err(E_BADHANDLE) };
    if c.rights & need != need {
        return Err(E_PERM);
    }
    let f = &procs()[slot];
    if matches!(f.state, State::Free | State::Dead) || f.personality == PERS_NATIVE {
        return Err(E_PEERCLOSED);
    }
    Ok(slot)
}

/// Daraja: the call-channel slot behind handle `h` of `pid`, with all of `need`.
pub(crate) fn chan_of(pid: usize, h: u64, need: u8) -> Result<usize, i64> {
    let c = procs()[pid].caps.get(h as usize).copied().filter(|c| c.valid).ok_or(E_BADHANDLE)?;
    let Kind::Chan { slot } = c.kind else { return Err(E_BADHANDLE) };
    if c.rights & need != need {
        return Err(E_PERM);
    }
    Ok(slot)
}

/// Write `v` at the start of `slot`'s data page (DATA_VA), before the process runs (`daraja bench` gives each test
/// program its count this way). Through the kernel's 1:1 map of the page's frame; nothing if the page is not there.
pub(crate) fn poke_data_u32(slot: usize, v: u32) {
    if let Some(fr) = mmu::user_frame_in(procs()[slot].root, DATA_VA) {
        // SAFETY: the frame of `slot`'s own data page, 1:1 mapped; the process has not run yet, nothing else holds it.
        unsafe { core::ptr::write_unaligned(crate::mem::virt_of(fr as u64).cast::<u32>(), v) }; // uaccess: the process's own data frame by its 1:1 address, before it runs (poke_data_u32)
    }
}

/// fproc_start's second half (AFR-0001 7.7): the foreign process `s` runs from `rip` with `rsp`, interrupts on, in
/// ring 3. The call's dispatch and daraja's L1.1 selftest both use it, so the test starts a process exactly as a
/// bridge does.
pub(crate) fn start_frame(s: usize, rip: u64, rsp: u64) {
    let p = &mut procs()[s];
    p.frame = ZERO_FRAME;
    p.frame.rip = rip;
    p.frame.rsp = rsp;
    p.frame.cs = USER_CS;
    p.frame.ss = USER_DS;
    p.frame.rflags = 0x202;
    p.state = State::Runnable;
}

/// The page-table root of `slot`.
pub(crate) fn root_of(slot: usize) -> u64 {
    procs()[slot].root
}

/// Count `pages` of foreign memory on the foreign process `foreign` (AFR-0001 7.7): its bridge's objects plus its own
/// memory stay within one process's cap, and every process's together within the total. Nothing is counted on refusal.
pub(crate) fn charge_foreign(foreign: usize, bridge: usize, pages: u32) -> Result<(), i64> {
    let (fp, bp) = (procs()[foreign].vmo_pages, procs()[bridge].vmo_pages);
    if fp as u64 + bp as u64 + pages as u64 > VMO_PROC_PAGES as u64 {
        return Err(E_NOMEM);
    }
    // single core, interrupts masked in the trap handler: the check and the add cannot interleave
    if VMO_RESERVED.load(Ordering::Relaxed) + pages as usize > VMO_ALL_PAGES {
        return Err(E_NOMEM);
    }
    VMO_RESERVED.fetch_add(pages as usize, Ordering::Relaxed);
    procs()[foreign].vmo_pages += pages;
    Ok(())
}

/// Give back what charge_foreign counted (an unmap, or a map that failed half way).
pub(crate) fn uncharge(slot: usize, pages: u32) {
    let p = &mut procs()[slot];
    let n = pages.min(p.vmo_pages);
    p.vmo_pages -= n;
    VMO_RESERVED.fetch_sub(n as usize, Ordering::Relaxed);
}

/// [ptr, ptr+len) is inside `pid`'s own mapped ring-3 pages; `pid` must be the running process (its space loaded).
pub(crate) fn user_buffer_ok(pid: usize, ptr: u64, len: u64) -> bool {
    // SAFETY: single core, inside the caller's system call.
    pid == unsafe { CURRENT } && user_range(ptr, len)
}

/// `vmo_create(size)`: a memory object of `size` bytes (a whole number of pages). Only the reservation is made here
/// (the per-process and the total cap); the frames come at `vmo_map`.
fn vmo_create(pid: usize, size: u64) -> u64 {
    if size == 0 || size % 4096 != 0 || size > (VMO_PROC_PAGES as u64) * 4096 {
        return err(if size != 0 && size % 4096 == 0 { E_NOMEM } else { E_INVAL });
    }
    let pages = (size / 4096) as u32;
    let p = &mut procs()[pid];
    // the pair's cap (AFR-0001 7.7): a bridge's objects and its foreign process's memory share one 32 MiB
    if p.vmo_pages + pages + partner_pages(pid) > VMO_PROC_PAGES {
        return err(E_NOMEM);
    }
    let Some(h) = p.caps.iter().position(|c| !c.valid) else { return err(E_NOMEM) };
    // single core, interrupts masked in the trap handler: the check and the add cannot interleave
    if VMO_RESERVED.load(Ordering::Relaxed) + pages as usize > VMO_ALL_PAGES {
        return err(E_NOMEM);
    }
    VMO_RESERVED.fetch_add(pages as usize, Ordering::Relaxed);
    p.vmo_pages += pages;
    p.caps[h] = Cap { valid: true, kind: Kind::Vmo { pages, va: 0, parked: false }, endpoint: 0, rights: R_READ | R_WRITE | R_MAP };
    h as u64
}

/// The lowest address in the map area where `pages` fit, with a guard page after them, clear of every other
/// mapping of this process and its guard page.
fn map_area_fit(p: &Proc, pages: u32) -> Option<u64> {
    let len = pages as u64 * 4096 + 4096;
    let taken = |a: u64| {
        p.caps.iter().any(|c| match c.kind {
            Kind::Vmo { pages: n, va, .. } if c.valid && va != 0 => a < va + n as u64 * 4096 + 4096 && va < a + len,
            _ => false,
        })
    };
    let mut starts = [MAP_LO; N_CAPS + 1];
    let mut k = 1;
    for c in p.caps.iter() {
        if let Kind::Vmo { pages: n, va, .. } = c.kind {
            if c.valid && va != 0 {
                starts[k] = va + n as u64 * 4096 + 4096;
                k += 1;
            }
        }
    }
    let mut best: Option<u64> = None;
    for &a in &starts[..k] {
        if a + len <= MAP_HI && !taken(a) && best.map_or(true, |b| a < b) {
            best = Some(a);
        }
    }
    best
}

/// `vmo_map(h, offset, len, prot)`: map the whole object, read and write, never executable. Its frames are taken
/// from the frame pool zeroed (`frame::alloc_for_workload`); if the pool hits `ui_reserve_frames()`, the ones taken
/// go back and nothing is mapped.
fn vmo_map(pid: usize, h: u64, offset: u64, len: u64, prot: u64) -> u64 {
    let p = &mut procs()[pid];
    let Some(c) = p.caps.get(h as usize).copied().filter(|c| c.valid) else { return err(E_BADHANDLE) };
    let Kind::Vmo { pages, va, .. } = c.kind else { return err(E_BADHANDLE) };
    if c.rights & R_MAP == 0 || prot & PROT_EXECUTE != 0 {
        return err(E_PERM);
    }
    if va != 0 || offset != 0 || len != pages as u64 * 4096 || prot != PROT_READ | PROT_WRITE {
        return err(E_INVAL);
    }
    if !mmu::nx() {
        // AFR-0001 7.6 promises pages that are never executable; without NX that cannot be kept, so no object is
        // mapped at all (every x86-64 CPU made since about 2004 has NX; the boot line says when one does not).
        // E_PERM, not E_NOMEM: no amount of freed memory helps, so a program must not retry (architect, 14 Nov)
        return err(E_PERM);
    }
    if !frame::workload_room(pages as usize) {
        return err(E_NOMEM);
    }
    let Some(at) = map_area_fit(p, pages) else { return err(E_NOMEM) };
    let t0 = crate::timer::cycles();
    for i in 0..pages as u64 {
        let ok = match frame::alloc_for_workload() {
            Some(fr) => mmu::map_user_in(p.root, at + i * 4096, fr as u64, true) || {
                frame::free(fr);
                false
            },
            None => false,
        };
        if !ok {
            for j in 0..i {
                if let Some(fr) = mmu::unmap_user_in(p.root, at + j * 4096) {
                    frame::free(fr as usize);
                }
            }
            return err(E_NOMEM);
        }
    }
    let us = crate::timer::cycles().saturating_sub(t0) * 1_000_000 / crate::timer::hz().max(1);
    let kib = pages as u64 * 4;
    if kib == 1024 {
        VMO_BENCH_1M.store(us, Ordering::Relaxed);
    } else if kib == 16 * 1024 {
        VMO_BENCH_16M.store(us, Ordering::Relaxed);
    }
    crate::kprintln!("[vmo] P{}: {} KiB mapped at {:#x}, zeroed, not executable ({} us)", pid, kib, at, us);
    p.caps[h as usize].kind = Kind::Vmo { pages, va: at, parked: false };
    at
}

/// `vmo_unmap(addr, len)`: the whole mapping of one object; its frames go back to the pool and its handle closes.
fn vmo_unmap(pid: usize, addr: u64, len: u64) -> u64 {
    let p = &mut procs()[pid];
    let Some(h) = p.caps.iter().position(|c| {
        matches!(c.kind, Kind::Vmo { pages, va, .. } if c.valid && va != 0 && va == addr && pages as u64 * 4096 == len)
    }) else {
        return err(E_INVAL);
    };
    let Kind::Vmo { pages, parked, .. } = p.caps[h].kind else { return err(E_INVAL) };
    if parked {
        for i in 0..pages as u64 {
            vault_drop_slot(pid as u16, addr + i * 4096);
        }
        vault_drop_if_empty();
    } else {
        for i in 0..pages as u64 {
            if let Some(fr) = mmu::unmap_user_in(p.root, addr + i * 4096) {
                frame::free(fr as usize);
            }
        }
    }
    p.caps[h] = NO_CAP;
    p.vmo_pages -= pages;
    VMO_RESERVED.fetch_sub(pages as usize, Ordering::Relaxed);
    0
}

// ------------------------------------------------------- the cell window (AFR-0001 7.6, S2) --

// ----------------------------------------------- the desk's own stack for the cell calls (S2) --

/// The desk's drawing is deep (glyphs, the flush, the plan step), and a timer interrupt can nest on top of it while
/// `cell_event` waits with interrupts open. A process's kernel stack is 16 KiB (heap::STACK_SIZE), so every desk
/// call made for a process runs here instead, as Nia's calls run on the boot stack (pc-cell3 on a cloud runner, 14 Nov: the
/// window drew, then the run hung with nothing more on the serial line).
const DESK_STACK: usize = 64 * 1024;
#[repr(C, align(16))]
struct DeskStack([u8; DESK_STACK]);
static mut DESK_STACK_MEM: DeskStack = DeskStack([0; DESK_STACK]);
/// The bottom bytes of the desk stack keep this pattern unless the stack overflowed into them.
const DESK_CANARY: u64 = 0xDE5C_57AC_CA9A_A1E5;
static mut DESK_ON: bool = false;
static mut DESK_JOB: Option<*mut dyn FnMut()> = None;

/// Physical address bounds `[start, end)` of `DESK_STACK_MEM` for `mem::refusal()`.
pub(crate) fn desk_stack_range() -> (u64, u64) {
    let base = core::ptr::addr_of!(DESK_STACK_MEM).addr();
    let s = base as u64;
    (s, s + DESK_STACK as u64)
}

extern "C" fn desk_trampoline() {
    // SAFETY: set by `on_desk` just before the switch, to a closure that lives on the caller's stack until it returns.
    unsafe {
        if let Some(j) = DESK_JOB {
            (*j)();
        }
    }
}

/// Run `f` on the desk's stack (directly if already there). Single core; interrupts may be open inside `f` (cell_event)
/// and a nested interrupt uses this stack too, which is why it is large.
fn on_desk<R>(f: impl FnOnce() -> R) -> R {
    // SAFETY: single core; DESK_ON and DESK_JOB are touched only here.
    if unsafe { DESK_ON } {
        return f();
    }
    let mut f = Some(f);
    let mut r = None;
    let mut job = || {
        if let Some(g) = f.take() {
            r = Some(g());
        }
    };
    let p: *mut (dyn FnMut() + '_) = &mut job;
    // SAFETY: the pointer is used only inside the switch below, while `job` is alive on this stack.
    let p: *mut (dyn FnMut() + 'static) = unsafe { core::mem::transmute(p) };
    // SAFETY: the stack is ours alone (DESK_ON); r12 keeps the old stack pointer across the call (callee-saved).
    unsafe {
        let base = core::ptr::addr_of_mut!(DESK_STACK_MEM) as *mut u64; // c2: a static's own address
        if *base != DESK_CANARY {
            core::ptr::write_volatile(base, DESK_CANARY); // uaccess: the kernel's own stack canary
        }
        DESK_ON = true;
        DESK_JOB = Some(p);
        let top = base as u64 + DESK_STACK as u64;
        core::arch::asm!(
            "mov r12, rsp",
            "mov rsp, {top}",
            "call {f}",
            "mov rsp, r12",
            top = in(reg) top,
            f = in(reg) desk_trampoline as extern "C" fn(),
            out("r12") _,
            clobber_abi("C"),
        );
        DESK_JOB = None;
        DESK_ON = false;
        if core::ptr::read_volatile(base) != DESK_CANARY { // uaccess: the kernel's own stack canary
            crate::kprintln!("[proc] the desk stack overflowed its {} KiB", DESK_STACK / 1024);
        }
    }
    r.expect("the desk job ran")
}

// ----------------------------------------------- the network stack for ring-3 socket calls --

/// `srv_pump`, `rx_demux_frame`, and `afriwall` conntrack/NAT/softAP calls run deep in unoptimized
/// debug builds while ring-3 processes only hold a `16 KiB` `KSTACK` (`heap::STACK_SIZE`). Run
/// kernel network polling/socket operations on this `64 KiB` stack (mirroring `on_desk`) so they
/// can never overflow `KSTACK` into adjacent heap blocks (`ConntrackTable`, `AFRI_SQM`, page tables).
const NET_STACK: usize = 64 * 1024;
#[repr(C, align(16))]
struct NetStack([u8; NET_STACK]);
static mut NET_STACK_MEM: NetStack = NetStack([0; NET_STACK]);
const NET_CANARY: u64 = 0x4E45_545F_5354_4143;
static mut NET_ON: bool = false;
static mut NET_JOB: Option<*mut dyn FnMut()> = None;

/// Physical address bounds `[start, end)` of `NET_STACK_MEM` for `mem::refusal()`.
pub(crate) fn net_stack_range() -> (u64, u64) {
    let base = core::ptr::addr_of!(NET_STACK_MEM).addr();
    let s = base as u64;
    (s, s + NET_STACK as u64)
}

extern "C" fn net_trampoline() {
    // SAFETY: set by `on_net` just before the switch, to a closure alive on the caller's stack.
    unsafe {
        if let Some(j) = NET_JOB {
            (*j)();
        }
    }
}

/// Run `f` on `NET_STACK_MEM` (directly if already on it). Single core; never call `switch()` inside `f`.
#[inline(never)]
fn on_net<R>(f: impl FnOnce() -> R) -> R {
    // SAFETY: single core; NET_ON and NET_JOB are touched only here.
    if unsafe { NET_ON } {
        return f();
    }
    let mut f = Some(f);
    let mut r = None;
    let mut job = || {
        if let Some(g) = f.take() {
            r = Some(g());
        }
    };
    let p: *mut (dyn FnMut() + '_) = &mut job;
    // SAFETY: the pointer is used only inside the switch below while `job` stays alive on this stack.
    let p: *mut (dyn FnMut() + 'static) = unsafe { core::mem::transmute(p) };
    // SAFETY: the stack is ours alone (`NET_ON`); `r12` preserves caller `rsp` across the trampoline call.
    unsafe {
        let base = core::ptr::addr_of_mut!(NET_STACK_MEM).cast::<u64>();
        if *base != NET_CANARY {
            core::ptr::write_volatile(base, NET_CANARY); // uaccess: the kernel's own stack canary
        }
        NET_ON = true;
        NET_JOB = Some(p);
        let top = base.add(NET_STACK / 8);
        core::arch::asm!(
            "mov r12, rsp",
            "mov rsp, {top}",
            "call {f}",
            "mov rsp, r12",
            top = in(reg) top,
            f = in(reg) net_trampoline as extern "C" fn(),
            out("r12") _,
            clobber_abi("C"),
        );
        NET_JOB = None;
        NET_ON = false;
        if core::ptr::read_volatile(base) != NET_CANARY { // uaccess: the kernel's own stack canary
            crate::kprintln!("[proc] the net stack overflowed its {} KiB", NET_STACK / 1024);
        }
    }
    r.expect("the net job ran")
}

/// The CELL handle `h` of process `pid`, with its title; `opened` asks that this process holds the window now.
fn cell_handle(pid: usize, h: u64, opened: bool) -> Result<&'static [u8], i64> {
    let c = procs()[pid].caps.get(h as usize).copied().filter(|c| c.valid).ok_or(E_BADHANDLE)?;
    let Kind::Cell { title } = c.kind else { return Err(E_PERM) };
    // SAFETY: single core, trap handler.
    if opened && unsafe { CELL_PID } != Some(pid) {
        return Err(E_PEERCLOSED);
    }
    Ok(title)
}

/// A desk owner-API result as a v1 result (AFR-0001 7.6's mapping).
fn desk_result(r: i32) -> u64 {
    use crate::desk::cell_abi as abi;
    match r {
        r if r >= 0 => r as u64,
        abi::ERR_ALREADY_OPEN => err(E_WOULDBLOCK),
        abi::ERR_NO_DESK | abi::ERR_NO_WINDOW | abi::ERR_BAD_WINDOW => err(E_PEERCLOSED),
        _ => err(E_INVAL),
    }
}

fn cell_open(pid: usize, h: u64, min_cols: u64, min_rows: u64) -> u64 {
    let title = match cell_handle(pid, h, false) {
        Ok(t) => t,
        Err(e) => return err(e),
    };
    if (min_cols as i64) < 0 || (min_rows as i64) < 0 {
        return err(E_INVAL);
    }
    let r = on_desk(|| crate::desk::app_cell_open(title, true, min_cols as i32, min_rows as i32));
    if r >= 0 {
        // SAFETY: single core, trap handler.
        unsafe { CELL_PID = Some(pid) };
        return 0;
    }
    desk_result(r)
}

fn cell_put(pid: usize, h: u64, col: u64, row: u64, ptr: u64, len: u64) -> u64 {
    if let Err(e) = cell_handle(pid, h, true) {
        return err(e);
    }
    if len % 2 != 0 || len > 240 || (col as i64) < 0 || (row as i64) < 0 {
        return err(E_INVAL);
    }
    if !user_range(ptr, len) {
        return err(E_FAULT);
    }
    let mut buf = [0u8; 240];
    // G2 part 3: the one door for user memory (pc/uaccess.rs), all or nothing
    if let Err(e) = crate::uaccess::from_user(ptr, &mut buf[..len as usize]) {
        return err(e);
    }
    let cells = &buf[..len as usize];
    desk_result(on_desk(|| crate::desk::app_cell_put(crate::desk::cell_abi::WIN, col as i32, row as i32, cells)))
}

/// SYS_SLEEP's wait: `ms` milliseconds with interrupts OPEN, `hlt` between looks at a TSC deadline (as WIN_GETKEY
/// waits), so the tick, the USB, network and keyboard polls and the serial line go on (the drivers' masked-time rule;
/// it was a masked spin of up to 5 s, the architect's finding of 22 Nov). Returns the ms slept, measured on the TSC.
/// A tick that lands here interrupted ring 0, so `preempt` leaves it alone; the tick path's other work (emu_poll,
/// xhci::poll, ps2::poll, screen::tick) touches nothing this wait holds: the caller's frame is read before and written
/// after, and no lock, console or desk state is held across it. Without a running boot-core timer (the boot's own
/// windows between lapic_init and lapic_timer_stop) or a TSC rate, it spins masked as before: a `hlt` could not wake.
fn sleep_open(ms: u64) -> u64 {
    let until = crate::timer::deadline_us(ms.saturating_mul(1000));
    if until.is_none() || !crate::cpu::boot_timer_on() {
        return crate::timer::busywait_ms(ms);
    }
    let t0 = crate::timer::cycles();
    while !crate::timer::past(until) {
        // the next tick (or any interrupt) wakes it; `sti; hlt` in one block, so none can slip between them
        crate::cpu::sti_hlt();
        crate::cpu::cli();
    }
    crate::timer::cycles().wrapping_sub(t0) * 1000 / crate::timer::hz().max(1)
}

/// Call 69: one row of UTF-8 text in colour runs (AFR-0001 7.6). The kernel only copies the buffer in through the
/// uaccess door and maps the desk's answer; the desk parses and checks it (a malformed buffer is E_INVAL).
fn cell_put_text(pid: usize, h: u64, col: u64, row: u64, ptr: u64, len: u64) -> u64 {
    if let Err(e) = cell_handle(pid, h, true) {
        return err(e);
    }
    if len < 2 || len > 1024 || col > i32::MAX as u64 || row > i32::MAX as u64 {
        return err(E_INVAL);
    }
    if !user_range(ptr, len) {
        return err(E_FAULT);
    }
    let mut buf = [0u8; 1024];
    if let Err(e) = crate::uaccess::from_user(ptr, &mut buf[..len as usize]) {
        return err(e);
    }
    let text = &buf[..len as usize];
    desk_result(on_desk(|| crate::desk::app_cell_put_text(crate::desk::cell_abi::WIN, col as i32, row as i32, text)))
}

/// Call 98 (`SYS_CELL_DRAW`, AFR-0001 7.10): `len == 0` queries logical content `(w | h << 16)`;
/// otherwise copies `1..=65536` bytes through `uaccess::from_user` into a heap buffer (off the
/// 16 KiB trap stack), validates all commands, and marks window damage for desk compositing.
fn cell_draw(pid: usize, h: u64, ptr: u64, len: u64) -> u64 {
    if let Err(e) = cell_handle(pid, h, true) {
        return err(e);
    }
    if len == 0 {
        let r = on_desk(|| crate::desk::app_cell_draw(crate::desk::cell_abi::WIN, &[]));
        return if r >= 0 { r as u64 } else { desk_result(r as i32) };
    }
    if len > 65_536 || (len & 3) != 0 {
        return err(E_INVAL);
    }
    if !user_range(ptr, len) {
        return err(E_FAULT);
    }
    let mut buf = alloc::vec![0u8; len as usize];
    if let Err(e) = crate::uaccess::from_user(ptr, &mut buf) {
        return err(e);
    }
    let r = on_desk(|| crate::desk::app_cell_draw(crate::desk::cell_abi::WIN, &buf));
    match r {
        0 => 0,
        -1 => err(E_INVAL),
        -2 => err(E_NOENT),
        -3 => err(E_NOMEM),
        v => desk_result(v as i32),
    }
}

/// Call 99 (`SYS_CELL_IMAGE`, AFR-0001 7.10): 5-arg strip upload (<= 64 KiB) or free (`len == 0`).
fn cell_image(pid: usize, h: u64, id_row: u64, wh: u64, ptr: u64, len: u64) -> u64 {
    if let Err(e) = cell_handle(pid, h, true) {
        return err(e);
    }
    let id = (id_row & 0xFFFF) as u16;
    let row_start = ((id_row >> 16) & 0xFFFF) as u16;
    let w = (wh & 0xFFFF) as u16;
    let h_px = ((wh >> 16) & 0xFFFF) as u16;
    if len == 0 {
        let r = on_desk(|| crate::desk::app_cell_image(crate::desk::cell_abi::WIN, id, row_start, w, h_px, &[]));
        return match r {
            0 => 0,
            -2 => err(E_NOENT),
            -3 => err(E_NOMEM),
            _ => err(E_INVAL),
        };
    }
    if len > 65_536 {
        return err(E_INVAL);
    }
    if !user_range(ptr, len) {
        return err(E_FAULT);
    }
    let mut buf = alloc::vec![0u8; len as usize];
    if let Err(e) = crate::uaccess::from_user(ptr, &mut buf) {
        return err(e);
    }
    let r = on_desk(|| crate::desk::app_cell_image(crate::desk::cell_abi::WIN, id, row_start, w, h_px, &buf));
    match r {
        0 => 0,
        -2 => err(E_NOENT),
        -3 => err(E_NOMEM),
        _ => err(E_INVAL),
    }
}

fn cell_vault_park() {
    // SAFETY: single core, called from quiescent `cell_event` on the desk stack.
    if let Some(pid) = unsafe { CELL_PID } {
        let _ = park_vmo_pages(pid);
    }
}

fn cell_vault_wake() -> bool {
    // SAFETY: single core, called from quiescent `cell_event` on the desk stack.
    if let Some(pid) = unsafe { CELL_PID } {
        let ok = wake_vmo_pages(pid).is_ok();
        if !ok {
            // SAFETY: single core.
            unsafe { CELL_WAKE_OOM = true };
        }
        ok
    } else {
        true
    }
}

/// Wait for an event with interrupts open (as WIN_GETKEY), so the serial line and the timer go on; the desk runs while
/// it waits, parking/waking `CELL_PID`'s writable VMOs cleanly via `PageVault`. A timer tick here interrupted the kernel,
/// so `preempt` leaves it alone.
fn cell_event(pid: usize, h: u64, timeout_ms: i64, f: &mut TrapFrame) {
    if let Err(e) = cell_handle(pid, h, true) {
        f.rax = err(e);
        return;
    }
    let t = if timeout_ms < 0 { -1 } else { timeout_ms.min(i32::MAX as i64) as i32 };
    // SAFETY: single core, interrupts masked before sti().
    unsafe { CELL_WAKE_OOM = false };
    wd_block(pid, true);
    crate::cpu::sti();
    let r = on_desk(|| crate::desk::app_cell_event_pc(t, cell_vault_park, cell_vault_wake));
    crate::cpu::cli();
    wd_block(pid, false);
    // SAFETY: single core, interrupts masked.
    if unsafe { CELL_WAKE_OOM } {
        // SAFETY: single core, interrupts masked.
        unsafe { CELL_WAKE_OOM = false };
        crate::kprintln!("[P{}] stopped: out of memory waking PageVault VMOs", pid);
        procs()[pid].state = State::Dead;
        ended(pid);
        switch(f);
        return;
    }
    f.rax = desk_result(r);
}

/// Process `pid` ended (exit, fault, Close anyway, the end of the run): if it had the window, it closes.
fn cell_ended(pid: usize) {
    // SAFETY: single core, interrupts masked.
    unsafe {
        if CELL_PID == Some(pid) {
            CELL_PID = None;
            on_desk(crate::desk::app_cell_gfx_clear);
            on_desk(crate::desk::cell_app_ended);
        }
    }
}

// ------------------------------------------------------------ the network (AFR-0001 7.6, S3) --

/// The network wait in progress: the caller, its deadline (counter cycles; 0 = none), when the desk was last looked
/// at, whether a close request stopped it, and when that was seen.
static mut WAIT_PID: usize = 0;
static mut WAIT_UNTIL: u64 = 0;
static mut WAIT_LOOK: u64 = 0;
static mut WAIT_CANCELED: bool = false;
static mut WAIT_SEEN_AT: u64 = 0;
/// Which stop ended the wait: STOP_CLOSE (the window's close request) or STOP_CTRLC (Ctrl+C on the console).
static mut WAIT_KIND: u32 = 0;
/// The kernel's copy of the bytes a send or recv moves (a static, not the 16 KiB kernel stack, which the desk pass in
/// `net_stop` also uses; one call at a time, single core).
static mut NET_BUF: [u8; crate::virtio::TCP_SEND_MAX] = [0; crate::virtio::TCP_SEND_MAX];

/// The kernel's copy of bytes for `vfs_read` (`<= 4096` B, static to keep the 16 KiB kernel stack light).
static mut VFS_IO_BUF: [u8; 4096] = [0; 4096];
/// Cooperative shutdown flag set on Ctrl+C during AfriHost server waits so all daemons exit together.
static mut SRV_STOP: bool = false;

// An address's class (7.6): shared with ARM since Dira S5c (virtio.rs).
use crate::virtio::{ip_class, CLASS_NAMES};

/// The NET handle `h` of process `pid`: `(outbound_classes, listen_ports, udp_port, egress_policy, multi)`.
fn net_handle(pid: usize, h: u64) -> Result<(u8, [u16; 4], u16, crate::afriwall::EgressPolicy, bool), i64> {
    let c = procs()[pid].caps.get(h as usize).copied().filter(|c| c.valid).ok_or(E_BADHANDLE)?;
    let Kind::Net { classes, listen_ports, udp_port, egress, multi, .. } = c.kind else { return Err(E_PERM) };
    Ok((classes, listen_ports, udp_port, egress, multi))
}

fn net_dhcp_ra_handle(pid: usize, h: u64) -> Result<(), i64> {
    let c = procs()[pid].caps.get(h as usize).copied().filter(|c| c.valid).ok_or(E_BADHANDLE)?;
    let Kind::Net { lan_dhcp_ra, .. } = c.kind else { return Err(E_PERM) };
    if !lan_dhcp_ra {
        return Err(E_PERM);
    }
    Ok(())
}

fn net_egress_allowed(
    classes: u8,
    egress: crate::afriwall::EgressPolicy,
    dst_ip: [u8; 4],
    dst_port: u16,
    proto: u8,
) -> bool {
    let Some(b) = ip_class(dst_ip) else {
        return false;
    };
    if classes == 0 || (classes & (1 << b)) == 0 {
        return false;
    }
    let pol_ok = match egress {
        crate::afriwall::EgressPolicy::FullWan => true,
        _ => egress.allows(dst_ip, dst_port, proto),
    };
    pol_ok && crate::virtio::afriwall_allows_egress(dst_ip, dst_port, proto)
}

enum ConnRef {
    Client { id: u32, multi: bool },
    Server { id: u32 },
}

/// The CONN / SrvConn handle `h` of process `pid`.
fn conn_ref(pid: usize, h: u64) -> Result<ConnRef, i64> {
    let c = procs()[pid].caps.get(h as usize).copied().filter(|c| c.valid).ok_or(E_BADHANDLE)?;
    match c.kind {
        Kind::Conn { id, multi } => Ok(ConnRef::Client { id, multi }),
        Kind::SrvConn { id } => Ok(ConnRef::Server { id }),
        _ => Err(E_BADHANDLE),
    }
}

fn proc_has_open_client(pid: usize) -> bool {
    procs()[pid]
        .caps
        .iter()
        .any(|c| c.valid && matches!(c.kind, Kind::Conn { id, .. } if crate::virtio::s3_is_open(id)))
}

fn srv_poll_ctrlc() -> bool {
    // SAFETY: single core, trap handler.
    unsafe {
        if SRV_STOP {
            return true;
        }
        while let Some(c) = crate::uart::getc() {
            if c == 3 {
                SRV_STOP = true;
                return true;
            }
        }
        false
    }
}

fn srv_stop() -> bool {
    srv_poll_ctrlc()
}

/// Run an AfriHost server network wait with interrupts open (`IF=1`) and `Ctrl+C` abort polling.
fn srv_wait<T>(f: impl FnOnce() -> T) -> T {
    on_net(|| {
        crate::virtio::set_net_abort(Some(srv_stop));
        crate::cpu::sti();
        let r = f();
        crate::cpu::cli();
        crate::virtio::set_net_abort(None);
        r
    })
}

enum WaitStep {
    RetryNow,
    Yielded,
    Error(i64),
}

fn srv_block_or_yield(pid: usize, f: &mut TrapFrame, timeout_ms: i64) -> WaitStep {
    if srv_poll_ctrlc() {
        procs()[pid].wait_deadline_ns = 0;
        return WaitStep::Error(E_CANCELED);
    }
    if timeout_ms == 0 {
        procs()[pid].wait_deadline_ns = 0;
        return WaitStep::Error(E_WOULDBLOCK);
    }
    let now = crate::timer::monotonic_ns();
    let deadline = if procs()[pid].wait_deadline_ns != 0 {
        procs()[pid].wait_deadline_ns
    } else if timeout_ms < 0 {
        u64::MAX
    } else {
        let d = now.saturating_add((timeout_ms.min(3_600_000) as u64).saturating_mul(1_000_000));
        procs()[pid].wait_deadline_ns = d;
        d
    };
    if now >= deadline {
        procs()[pid].wait_deadline_ns = 0;
        return WaitStep::Error(E_WOULDBLOCK);
    }
    wd_block(pid, true);
    crate::cpu::sti_hlt();
    crate::cpu::cli();
    wd_block(pid, false);
    on_net(|| crate::virtio::srv_pump());
    if srv_poll_ctrlc() {
        procs()[pid].wait_deadline_ns = 0;
        return WaitStep::Error(E_CANCELED);
    }
    if crate::timer::monotonic_ns() >= deadline {
        procs()[pid].wait_deadline_ns = 0;
        return WaitStep::Error(E_WOULDBLOCK);
    }
    if next_runnable(pid).is_some() {
        f.rip = f.rip.wrapping_sub(2);
        procs()[pid].state = State::Runnable;
        switch(f);
        return WaitStep::Yielded;
    }
    WaitStep::RetryNow
}

/// `pid` holds the window and it has a close request waiting (or is gone): a network call returns E_CANCELED.
fn close_pending(pid: usize) -> bool {
    // SAFETY: single core, trap handler.
    (unsafe { CELL_PID }) == Some(pid) && crate::desk::cell_close_pending()
}

/// The stop hook while a network call waits (virtio.rs asks it every 256 spins): the call's deadline, or, looked at
/// every 10 ms, a close request on the caller's window. While it looks, the serial line's bytes go to the desk and the
/// desk runs, as in `cell_event`'s wait (keys stay queued for `cell_event`).
fn net_stop() -> bool {
    // SAFETY: single core; the statics are set by `net_wait` around this call's wait only.
    unsafe {
        if WAIT_CANCELED {
            return true;
        }
        let now = crate::timer::cycles();
        if WAIT_UNTIL != 0 && now >= WAIT_UNTIL {
            return true;
        }
        if now.wrapping_sub(WAIT_LOOK) < crate::timer::hz().max(1) / 100 {
            return false;
        }
        WAIT_LOOK = now;
        if CELL_PID != Some(WAIT_PID) {
            // a process with no window: Ctrl+C on the console (the serial line the person types on, the same source
            // as the shell's own Ctrl+C) stops its wait, as a close request does a window's (architect's S4, Q3)
            while let Some(c) = crate::uart::getc() {
                if c == 3 {
                    WAIT_CANCELED = true;
                    WAIT_KIND = STOP_CTRLC;
                    WAIT_SEEN_AT = crate::timer::cycles();
                }
            }
            return WAIT_CANCELED;
        }
        on_desk(|| {
            while let Some(b) = crate::uart::getc() {
                crate::desk::cell_serial_byte(b);
            }
            if !crate::desk::cell_forced() {
                crate::desk::app_tick();
            }
        });
        if crate::desk::cell_close_pending() {
            WAIT_CANCELED = true;
            WAIT_KIND = STOP_CLOSE;
            WAIT_SEEN_AT = crate::timer::cycles();
        }
        WAIT_CANCELED
    }
}

/// Run `f` (a network wait) for process `pid` with interrupts open, as `cell_event` waits, under the stop hook;
/// `timeout_ms` negative = no limit. Returns its result and whether a close request stopped it.
fn net_wait<T>(pid: usize, timeout_ms: i64, f: impl FnOnce() -> T) -> (T, bool) {
    let hz = crate::timer::hz().max(1);
    // SAFETY: single core, inside the caller's system call; nothing else uses these.
    unsafe {
        WAIT_PID = pid;
        WAIT_CANCELED = false;
        WAIT_KIND = 0;
        WAIT_LOOK = 0;
        WAIT_UNTIL = if timeout_ms < 0 {
            0
        } else {
            crate::timer::cycles().saturating_add((timeout_ms.min(3_600_000) as u64 * hz / 1000).max(1))
        };
    }
    on_net(|| {
        wd_block(pid, true);
        crate::virtio::set_net_abort(Some(net_stop));
        crate::cpu::sti();
        let r = f();
        crate::cpu::cli();
        crate::virtio::set_net_abort(None);
        wd_block(pid, false);
        // SAFETY: as above.
        (r, unsafe { WAIT_CANCELED })
    })
}

/// A wait stopped by a close request: the `S3` socket `reset_id` is reset at once (7.6), with the line pc-net3 grades.
fn net_canceled(pid: usize, call: &str, reset_id: u32) -> u64 {
    // SAFETY: single core, trap handler; a stop found before the wait began (close_pending) is seen now.
    let (seen, kind) = unsafe {
        if WAIT_KIND == 0 {
            WAIT_KIND = STOP_CLOSE;
            WAIT_SEEN_AT = crate::timer::cycles();
        }
        (WAIT_SEEN_AT, WAIT_KIND)
    };
    let ms = crate::timer::cycles().saturating_sub(seen) * 1000 / crate::timer::hz().max(1);
    let what = if kind == STOP_CTRLC { "Ctrl+C on the console" } else { "the close request" };
    crate::kprintln!("[net] P{} {}: E_CANCELED {} ms after {} was seen", pid, call, ms, what);
    if procs()[pid].block {
        // the process reads when the kernel saw the stop, and which (userland/dira: "N ms after it was asked")
        // inside pid's own system call its space is the current one and its data page is always mapped; the bytes
        // still go through the one door (G2 part 3: a raw write here would halt the PC under SMAP)
        let _ = crate::uaccess::to_user(BLOCK_STOP_TSC, &seen.to_le_bytes());
        let _ = crate::uaccess::to_user(BLOCK_STOP_KIND, &kind.to_le_bytes());
    }
    if reset_id != 0 {
        on_net(|| crate::virtio::s3_reset(reset_id, "a close request"));
    }
    err(E_CANCELED)
}

fn s3_conn_err(e: crate::virtio::ConnErr) -> i64 {
    use crate::virtio::ConnErr;
    match e {
        ConnErr::Busy => E_WOULDBLOCK,
        ConnErr::NoRoute => E_NOROUTE,
        ConnErr::TooBig => E_TOOBIG,
        ConnErr::Stopped => E_CANCELED,
        _ => E_PEERCLOSED,
    }
}

/// Returns `true` if `f.rax` was set; `false` if caller yielded via `switch(f)`.
fn tcp_dial(pid: usize, f: &mut TrapFrame, h: u64, ip: u64, port: u64, timeout_ms: i64) -> bool {
    let (classes, _, _, egress, multi) = match net_handle(pid, h) {
        Ok(c) => c,
        Err(e) => {
            f.rax = err(e);
            return true;
        }
    };
    if procs()[pid].dialing_conn != 0 {
        let id = procs()[pid].dialing_conn;
        loop {
            match on_net(|| crate::virtio::s3_dial_poll(id)) {
                Some(Ok(())) => {
                    procs()[pid].wait_deadline_ns = 0;
                    procs()[pid].dialing_conn = 0;
                    crate::virtio::s3_set_unbounded_in(id, true);
                    let Some(slot) = procs()[pid].caps.iter().position(|c| !c.valid) else {
                        on_net(|| crate::virtio::s3_reset(id, "no handle slot"));
                        f.rax = err(E_NOMEM);
                        return true;
                    };
                    procs()[pid].caps[slot] = Cap {
                        valid: true,
                        kind: Kind::Conn { id, multi: true },
                        endpoint: 0,
                        rights: R_READ | R_WRITE | R_WAIT,
                    };
                    f.rax = slot as u64;
                    return true;
                }
                Some(Err(e)) => {
                    procs()[pid].wait_deadline_ns = 0;
                    procs()[pid].dialing_conn = 0;
                    f.rax = err(s3_conn_err(e));
                    return true;
                }
                None => match srv_block_or_yield(pid, f, timeout_ms) {
                    WaitStep::RetryNow => continue,
                    WaitStep::Yielded => return false,
                    WaitStep::Error(e) => {
                        procs()[pid].dialing_conn = 0;
                        on_net(|| crate::virtio::s3_reset(id, "dial timeout"));
                        f.rax = err(e);
                        return true;
                    }
                },
            }
        }
    }

    if ip > u32::MAX as u64 || port == 0 || port > 0xFFFF {
        f.rax = err(E_INVAL);
        return true;
    }
    let a = (ip as u32).to_be_bytes();
    let class = ip_class(a);
    let allowed = net_egress_allowed(classes, egress, a, port as u16, crate::afriwall::PROTO_TCP);
    crate::kprintln!(
        "[net] P{} dial {}.{}.{}.{}:{} ({}){}",
        pid, a[0], a[1], a[2], a[3], port,
        class.map_or("never allowed", |b| CLASS_NAMES[b as usize]),
        if allowed { "" } else { ": refused" }
    );
    if !allowed {
        f.rax = err(E_PERM);
        return true;
    }
    if !multi && proc_has_open_client(pid) {
        f.rax = err(E_WOULDBLOCK);
        return true;
    }
    let Some(slot) = procs()[pid].caps.iter().position(|c| !c.valid) else {
        f.rax = err(E_NOMEM);
        return true;
    };
    if close_pending(pid) {
        f.rax = err(E_CANCELED);
        return true;
    }
    if multi {
        match srv_wait(|| crate::virtio::s3_dial_start(a, port as u16, false)) {
            Ok(id) => {
                procs()[pid].dialing_conn = id;
                loop {
                    match on_net(|| crate::virtio::s3_dial_poll(id)) {
                        Some(Ok(())) => {
                            procs()[pid].wait_deadline_ns = 0;
                            procs()[pid].dialing_conn = 0;
                            crate::virtio::s3_set_unbounded_in(id, true);
                            procs()[pid].caps[slot] = Cap {
                                valid: true,
                                kind: Kind::Conn { id, multi: true },
                                endpoint: 0,
                                rights: R_READ | R_WRITE | R_WAIT,
                            };
                            f.rax = slot as u64;
                            return true;
                        }
                        Some(Err(e)) => {
                            procs()[pid].wait_deadline_ns = 0;
                            procs()[pid].dialing_conn = 0;
                            f.rax = err(s3_conn_err(e));
                            return true;
                        }
                        None => match srv_block_or_yield(pid, f, timeout_ms) {
                            WaitStep::RetryNow => continue,
                            WaitStep::Yielded => return false,
                            WaitStep::Error(e) => {
                                procs()[pid].dialing_conn = 0;
                                on_net(|| crate::virtio::s3_reset(id, "dial timeout"));
                                f.rax = err(e);
                                return true;
                            }
                        },
                    }
                }
            }
            Err(e) => {
                f.rax = err(s3_conn_err(e));
                return true;
            }
        }
    }
    let (r, canceled) = net_wait(pid, timeout_ms, || crate::virtio::s3_dial_with_log(a, port as u16, true));
    f.rax = match r {
        Ok(id) => {
            procs()[pid].caps[slot] = Cap {
                valid: true,
                kind: Kind::Conn { id, multi: false },
                endpoint: 0,
                rights: R_READ | R_WRITE | R_WAIT,
            };
            slot as u64
        }
        Err(_) if canceled => net_canceled(pid, "dial", 0),
        Err(e) => err(s3_conn_err(e)),
    };
    true
}

/// Returns `true` if `f.rax` was set; `false` if caller yielded via `switch(f)`.
fn tcp_send(pid: usize, f: &mut TrapFrame, h: u64, ptr: u64, len: u64) -> bool {
    let cref = match conn_ref(pid, h) {
        Ok(c) => c,
        Err(e) => {
            f.rax = err(e);
            return true;
        }
    };
    if len == 0 || len > crate::virtio::TCP_SEND_MAX as u64 {
        f.rax = err(E_INVAL);
        return true;
    }
    if !user_range(ptr, len) {
        f.rax = err(E_FAULT);
        return true;
    }
    let n = len as usize;
    // SAFETY: single core; NET_BUF is this call's alone.
    let buf = unsafe { &mut *core::ptr::addr_of_mut!(NET_BUF) };
    // G2 part 3: the bytes come through the one door, all or nothing
    if let Err(e) = crate::uaccess::from_user(ptr, &mut buf[..n]) {
        f.rax = err(e);
        return true;
    }
    match cref {
        ConnRef::Client { id, multi } => {
            if !crate::virtio::s3_is_open(id) {
                f.rax = err(E_PEERCLOSED);
                return true;
            }
            if close_pending(pid) {
                f.rax = net_canceled(pid, "send", id);
                return true;
            }
            if multi {
                match srv_wait(|| crate::virtio::s3_send_chunked(id, &buf[..n])) {
                    Ok(k) => {
                        procs()[pid].wait_deadline_ns = 0;
                        f.rax = k as u64;
                        return true;
                    }
                    Err(crate::virtio::ConnErr::Busy) => match srv_block_or_yield(pid, f, 2000) {
                        WaitStep::RetryNow => {
                            f.rax = err(E_WOULDBLOCK);
                            return true;
                        }
                        WaitStep::Yielded => return false,
                        WaitStep::Error(e) => {
                            f.rax = err(e);
                            return true;
                        }
                    },
                    Err(e) => {
                        procs()[pid].wait_deadline_ns = 0;
                        f.rax = err(s3_conn_err(e));
                        return true;
                    }
                }
            }
            let (r, canceled) = net_wait(pid, -1, || crate::virtio::s3_send_chunked(id, &buf[..n]));
            f.rax = match r {
                Ok(k) => k as u64,
                Err(_) if canceled => net_canceled(pid, "send", id),
                Err(crate::virtio::ConnErr::TooBig) => err(E_TOOBIG),
                Err(crate::virtio::ConnErr::Busy) => err(E_WOULDBLOCK),
                Err(_) => err(E_PEERCLOSED),
            };
            true
        }
        ConnRef::Server { id } => {
            if srv_poll_ctrlc() {
                f.rax = err(E_CANCELED);
                return true;
            }
            match srv_wait(|| crate::virtio::srv_conn_send_chunked(id, &buf[..n])) {
                Ok(k) => {
                    procs()[pid].wait_deadline_ns = 0;
                    f.rax = k as u64;
                    true
                }
                Err(crate::virtio::ConnErr::Busy) => match srv_block_or_yield(pid, f, 2000) {
                    WaitStep::RetryNow => {
                        f.rax = err(E_WOULDBLOCK);
                        true
                    }
                    WaitStep::Yielded => false,
                    WaitStep::Error(e) => {
                        f.rax = err(e);
                        true
                    }
                },
                Err(crate::virtio::ConnErr::Stopped) => {
                    procs()[pid].wait_deadline_ns = 0;
                    f.rax = err(E_CANCELED);
                    true
                }
                Err(crate::virtio::ConnErr::TooBig) => {
                    procs()[pid].wait_deadline_ns = 0;
                    f.rax = err(E_TOOBIG);
                    true
                }
                Err(_) => {
                    procs()[pid].wait_deadline_ns = 0;
                    f.rax = err(E_PEERCLOSED);
                    true
                }
            }
        }
    }
}

/// Returns `true` if `f.rax` was set; `false` if caller yielded via `switch(f)`.
fn tcp_recv(pid: usize, f: &mut TrapFrame, h: u64, ptr: u64, cap: u64, timeout_ms: i64) -> bool {
    let cref = match conn_ref(pid, h) {
        Ok(c) => c,
        Err(e) => {
            f.rax = err(e);
            return true;
        }
    };
    if cap == 0 {
        f.rax = err(E_INVAL);
        return true;
    }
    let n = cap.min(crate::virtio::TCP_SEND_MAX as u64);
    // the whole buffer must be the caller's and writable for ring 3 before the wait (its code pages are inside
    // user_range but read-only: a kernel write there would fault in ring 0)
    if !user_range(ptr, n) || !crate::uaccess::user_pages_ok(ptr, n, true) {
        f.rax = err(E_FAULT);
        return true;
    }
    match cref {
        ConnRef::Client { id, multi } => {
            if !crate::virtio::s3_is_open(id) {
                f.rax = err(E_PEERCLOSED);
                return true;
            }
            if close_pending(pid) {
                f.rax = net_canceled(pid, "recv", id);
                return true;
            }
            if multi {
                loop {
                    // SAFETY: single core; NET_BUF is this call's alone.
                    let buf = unsafe { &mut *core::ptr::addr_of_mut!(NET_BUF) };
                    match on_net(|| crate::virtio::s3_try_recv(id, &mut buf[..n as usize])) {
                        Ok(Some(k)) => {
                            procs()[pid].wait_deadline_ns = 0;
                            f.rax = if k == 0 {
                                0
                            } else {
                                match crate::uaccess::to_user(ptr, &buf[..k]) {
                                    Ok(()) => k as u64,
                                    Err(e) => err(e),
                                }
                            };
                            return true;
                        }
                        Ok(None) => match srv_block_or_yield(pid, f, timeout_ms) {
                            WaitStep::RetryNow => continue,
                            WaitStep::Yielded => return false,
                            WaitStep::Error(e) => {
                                f.rax = err(e);
                                return true;
                            }
                        },
                        Err(e) => {
                            procs()[pid].wait_deadline_ns = 0;
                            f.rax = err(s3_conn_err(e));
                            return true;
                        }
                    }
                }
            }
            // SAFETY: single core; NET_BUF is this call's alone.
            let buf = unsafe { &mut *core::ptr::addr_of_mut!(NET_BUF) };
            let (r, canceled) = net_wait(pid, timeout_ms, || crate::virtio::s3_recv(id, &mut buf[..n as usize]));
            use crate::virtio::ConnErr;
            f.rax = match r {
                Ok(k) => match crate::uaccess::to_user(ptr, &buf[..k]) {
                    Ok(()) => k as u64,
                    Err(e) => err(e),
                },
                Err(ConnErr::Stopped) if canceled => net_canceled(pid, "recv", id),
                Err(ConnErr::Stopped) => err(E_WOULDBLOCK),
                Err(ConnErr::TooBig) => {
                    crate::kprintln!("[net] P{} recv: past 4 MiB on this connection (E_TOOBIG, reset)", pid);
                    err(E_TOOBIG)
                }
                Err(_) => err(E_PEERCLOSED),
            };
            true
        }
        ConnRef::Server { id } => loop {
            // SAFETY: single core; NET_BUF is this call's alone.
            let buf = unsafe { &mut *core::ptr::addr_of_mut!(NET_BUF) };
            match on_net(|| crate::virtio::srv_conn_try_recv(id, &mut buf[..n as usize])) {
                Ok(Some(k)) => {
                    procs()[pid].wait_deadline_ns = 0;
                    f.rax = if k == 0 {
                        0
                    } else {
                        match crate::uaccess::to_user(ptr, &buf[..k]) {
                            Ok(()) => k as u64,
                            Err(e) => err(e),
                        }
                    };
                    return true;
                }
                Ok(None) => match srv_block_or_yield(pid, f, timeout_ms) {
                    WaitStep::RetryNow => continue,
                    WaitStep::Yielded => return false,
                    WaitStep::Error(e) => {
                        f.rax = err(e);
                        return true;
                    }
                },
                Err(_) => {
                    procs()[pid].wait_deadline_ns = 0;
                    f.rax = err(E_PEERCLOSED);
                    return true;
                }
            }
        },
    }
}

/// `tcp_close(h, how)`: closes a `Conn`, `TcpListener`, `SrvConn`, or `UdpSock` handle.
fn tcp_close(pid: usize, h: u64, how: u64) -> u64 {
    let Some(c) = procs()[pid].caps.get(h as usize).copied().filter(|c| c.valid) else {
        return err(E_BADHANDLE);
    };
    match c.kind {
        Kind::Conn { id, multi } => {
            if crate::virtio::s3_is_open(id) {
                if how & 1 != 0 {
                    on_net(|| crate::virtio::s3_reset(id, "closed at once by its process"));
                } else if multi {
                    srv_wait(|| crate::virtio::s3_close(id));
                } else {
                    on_net(|| crate::virtio::s3_close(id));
                }
            }
        }
        Kind::TcpListener { id, .. } => on_net(|| crate::virtio::srv_close_listener(id)),
        Kind::SrvConn { id } => srv_wait(|| crate::virtio::srv_close_conn(id, how & 1 != 0)),
        Kind::UdpSock { id, .. } => on_net(|| crate::virtio::srv_close_udp(id)),
        _ => return err(E_BADHANDLE),
    }
    procs()[pid].caps[h as usize] = NO_CAP;
    0
}

fn dns_a(pid: usize, h: u64, ptr: u64, len: u64, timeout_ms: i64) -> u64 {
    let (classes, _, _, egress, multi) = match net_handle(pid, h) {
        Ok(c) => c,
        Err(e) => return err(e),
    };
    if (classes & !0b01000) == 0 || matches!(egress, crate::afriwall::EgressPolicy::Offline) {
        return err(E_PERM);
    }
    if len == 0 || len > 253 {
        return err(E_INVAL);
    }
    if !user_range(ptr, len) {
        return err(E_FAULT);
    }
    let mut nb = [0u8; 253];
    if let Err(e) = crate::uaccess::from_user(ptr, &mut nb[..len as usize]) {
        return err(e);
    }
    let Ok(name) = core::str::from_utf8(&nb[..len as usize]) else { return err(E_INVAL) };
    let mut q = [0u8; 260];
    if crate::dnscheck::question(name, &mut q).is_none() {
        return err(E_INVAL);
    }
    if !multi && proc_has_open_client(pid) {
        return err(E_WOULDBLOCK);
    }
    if close_pending(pid) {
        return err(E_CANCELED);
    }
    let (r, canceled) = net_wait(pid, timeout_ms, || {
        if !crate::virtio::lease_stoppable() {
            return Err(E_NOROUTE);
        }
        let dns_ip = crate::virtio::dhcp_dns();
        if !net_egress_allowed(classes, egress, dns_ip, 53, crate::afriwall::PROTO_UDP) {
            return Err(E_PERM);
        }
        crate::virtio::dns_resolve_routed(name).ok_or(E_PEERCLOSED)
    });
    match r {
        Ok(a) => u32::from_be_bytes(a) as u64,
        Err(_) if canceled => net_canceled(pid, "dns_a", 0),
        Err(e) => err(e),
    }
}

fn dns_mx(
    pid: usize,
    h: u64,
    name_ptr: u64,
    name_len: u64,
    out_ptr: u64,
    out_cap: u64,
    timeout_ms: i64,
) -> u64 {
    let (classes, _, _, egress, multi) = match net_handle(pid, h) {
        Ok(c) => c,
        Err(e) => return err(e),
    };
    if (classes & !0b01000) == 0 || matches!(egress, crate::afriwall::EgressPolicy::Offline) {
        return err(E_PERM);
    }
    if name_len == 0 || name_len > 253 || out_cap == 0 {
        return err(E_INVAL);
    }
    let check_cap = out_cap.min(253);
    if !user_range(name_ptr, name_len)
        || !user_range(out_ptr, check_cap)
        || !crate::uaccess::user_pages_ok(out_ptr, check_cap, true)
    {
        return err(E_FAULT);
    }
    let mut nb = [0u8; 253];
    if let Err(e) = crate::uaccess::from_user(name_ptr, &mut nb[..name_len as usize]) {
        return err(e);
    }
    let Ok(name) = core::str::from_utf8(&nb[..name_len as usize]) else {
        return err(E_INVAL);
    };
    let mut q = [0u8; 260];
    if crate::dnscheck::question_mx(name, &mut q).is_none() {
        return err(E_INVAL);
    }
    if !multi && proc_has_open_client(pid) {
        return err(E_WOULDBLOCK);
    }
    if close_pending(pid) {
        return err(E_CANCELED);
    }
    let (r, canceled) = net_wait(pid, timeout_ms, || {
        if !crate::virtio::lease_stoppable() {
            return Err(E_NOROUTE);
        }
        let dns_ip = crate::virtio::dhcp_dns();
        if !net_egress_allowed(classes, egress, dns_ip, 53, crate::afriwall::PROTO_UDP) {
            return Err(E_PERM);
        }
        crate::virtio::s3_dns_resolve_mx_routed(name).ok_or(E_PEERCLOSED)
    });
    match r {
        Ok((host, hlen)) => {
            if (hlen as u64) > out_cap {
                return err(E_TOOBIG);
            }
            match crate::uaccess::to_user(out_ptr, &host[..hlen]) {
                Ok(()) => hlen as u64,
                Err(e) => err(e),
            }
        }
        Err(_) if canceled => net_canceled(pid, "dns_mx", 0),
        Err(e) => err(e),
    }
}

fn tcp_listen(pid: usize, h: u64, port: u64, backlog: u64) -> u64 {
    let (_, listen_ports, _, _, _) = match net_handle(pid, h) {
        Ok(v) => v,
        Err(e) => return err(e),
    };
    if port == 0 || port > 0xFFFF || backlog == 0 {
        return err(E_INVAL);
    }
    let p16 = port as u16;
    if !listen_ports.contains(&p16) {
        return err(E_PERM);
    }
    let Some(slot) = procs()[pid].caps.iter().position(|c| !c.valid) else {
        return err(E_NOMEM);
    };
    match on_net(|| crate::virtio::srv_listen(p16)) {
        Ok(id) => {
            procs()[pid].caps[slot] = Cap {
                valid: true,
                kind: Kind::TcpListener { id, port: p16 },
                endpoint: 0,
                rights: R_READ | R_WRITE | R_WAIT,
            };
            slot as u64
        }
        Err(e) => err(e as i64),
    }
}

/// Returns `true` if `f.rax` was set; `false` if caller yielded via `switch(f)`.
fn tcp_accept(pid: usize, f: &mut TrapFrame, h: u64, peer_out_ptr: u64, timeout_ms: i64) -> bool {
    let Some(c) = procs()[pid].caps.get(h as usize).copied().filter(|c| c.valid) else {
        f.rax = err(E_BADHANDLE);
        return true;
    };
    let Kind::TcpListener { id, .. } = c.kind else {
        f.rax = err(E_PERM);
        return true;
    };
    if !user_range(peer_out_ptr, 8) || !crate::uaccess::user_pages_ok(peer_out_ptr, 8, true) {
        f.rax = err(E_FAULT);
        return true;
    }
    let Some(slot) = procs()[pid].caps.iter().position(|c| !c.valid) else {
        f.rax = err(E_NOMEM);
        return true;
    };
    loop {
        match on_net(|| crate::virtio::srv_try_accept(id)) {
            Ok(Some((conn_id, peer_ip, peer_port))) => {
                procs()[pid].wait_deadline_ns = 0;
                let mut peer = [0u8; 8];
                peer[..4].copy_from_slice(&peer_ip);
                peer[4..6].copy_from_slice(&peer_port.to_be_bytes());
                if let Err(e) = crate::uaccess::to_user(peer_out_ptr, &peer) {
                    srv_wait(|| crate::virtio::srv_close_conn(conn_id, true));
                    f.rax = err(e);
                    return true;
                }
                procs()[pid].caps[slot] = Cap {
                    valid: true,
                    kind: Kind::SrvConn { id: conn_id },
                    endpoint: 0,
                    rights: R_READ | R_WRITE | R_WAIT,
                };
                f.rax = slot as u64;
                return true;
            }
            Ok(None) => match srv_block_or_yield(pid, f, timeout_ms) {
                WaitStep::RetryNow => continue,
                WaitStep::Yielded => return false,
                WaitStep::Error(e) => {
                    f.rax = err(e);
                    return true;
                }
            },
            Err(e) => {
                procs()[pid].wait_deadline_ns = 0;
                f.rax = err(e as i64);
                return true;
            }
        }
    }
}

fn udp_bind(pid: usize, h: u64, port: u64) -> u64 {
    let c = match procs()[pid].caps.get(h as usize).copied().filter(|c| c.valid) {
        Some(v) => v,
        None => return err(E_BADHANDLE),
    };
    let Kind::Net { classes, udp_port, egress, lan_dhcp_ra, .. } = c.kind else {
        return err(E_PERM);
    };
    if port == 0 || port > 0xFFFF {
        return err(E_INVAL);
    }
    let p16 = port as u16;
    if udp_port == 0 || p16 != udp_port {
        return err(E_PERM);
    }
    if p16 == 51821 && (classes == 0 || matches!(egress, crate::afriwall::EgressPolicy::Offline)) {
        return err(E_PERM);
    }
    let Some(slot) = procs()[pid].caps.iter().position(|c| !c.valid) else {
        return err(E_NOMEM);
    };
    let bind_res = on_net(|| {
        if lan_dhcp_ra {
            crate::virtio::srv_udp_bind_lan(p16)
        } else if p16 == 51821 {
            crate::virtio::srv_udp_bind_cluster(
                p16,
                matches!(egress, crate::afriwall::EgressPolicy::LanOnly),
            )
        } else {
            crate::virtio::srv_udp_bind_with_role(p16, classes == 0 && udp_port != 0)
        }
    });
    match bind_res {
        Ok(id) => {
            procs()[pid].caps[slot] = Cap {
                valid: true,
                kind: Kind::UdpSock { id, port: p16, classes, egress, lan_dhcp_ra },
                endpoint: 0,
                rights: R_READ | R_WRITE | R_WAIT,
            };
            slot as u64
        }
        Err(e) => err(e as i64),
    }
}

/// Returns `true` if `f.rax` was set; `false` if caller yielded via `switch(f)`.
fn udp_recv_from(
    pid: usize,
    f: &mut TrapFrame,
    h: u64,
    buf_ptr: u64,
    cap: u64,
    addr_out_ptr: u64,
    timeout_ms: i64,
) -> bool {
    let Some(c) = procs()[pid].caps.get(h as usize).copied().filter(|c| c.valid) else {
        f.rax = err(E_BADHANDLE);
        return true;
    };
    let Kind::UdpSock { id, lan_dhcp_ra, .. } = c.kind else {
        f.rax = err(E_PERM);
        return true;
    };
    if cap == 0 {
        f.rax = err(E_INVAL);
        return true;
    }
    let n = cap.min(512);
    if !user_range(buf_ptr, n)
        || !crate::uaccess::user_pages_ok(buf_ptr, n, true)
        || !user_range(addr_out_ptr, 8)
        || !crate::uaccess::user_pages_ok(addr_out_ptr, 8, true)
    {
        f.rax = err(E_FAULT);
        return true;
    }
    loop {
        // SAFETY: single core; NET_BUF is this call's alone.
        let kbuf = unsafe { &mut *core::ptr::addr_of_mut!(NET_BUF) };
        match on_net(|| crate::virtio::srv_udp_try_recv_vlan(id, &mut kbuf[..n as usize])) {
            Ok(Some((got, src_ip, src_port, vlan_id))) => {
                procs()[pid].wait_deadline_ns = 0;
                let mut peer = [0u8; 8];
                peer[..4].copy_from_slice(&src_ip);
                peer[4..6].copy_from_slice(&src_port.to_be_bytes());
                if lan_dhcp_ra {
                    peer[6..8].copy_from_slice(&vlan_id.to_be_bytes());
                }
                if let Err(e) = crate::uaccess::to_user(buf_ptr, &kbuf[..got]) {
                    f.rax = err(e);
                    return true;
                }
                f.rax = match crate::uaccess::to_user(addr_out_ptr, &peer) {
                    Ok(()) => got as u64,
                    Err(e) => err(e),
                };
                return true;
            }
            Ok(None) => match srv_block_or_yield(pid, f, timeout_ms) {
                WaitStep::RetryNow => continue,
                WaitStep::Yielded => return false,
                WaitStep::Error(e) => {
                    f.rax = err(e);
                    return true;
                }
            },
            Err(e) => {
                procs()[pid].wait_deadline_ns = 0;
                f.rax = err(e as i64);
                return true;
            }
        }
    }
}

fn udp_send_to(pid: usize, h: u64, buf_ptr: u64, len: u64, addr_ptr: u64) -> u64 {
    let Some(c) = procs()[pid].caps.get(h as usize).copied().filter(|c| c.valid) else {
        return err(E_BADHANDLE);
    };
    let Kind::UdpSock { id, port: sock_port, classes, egress, lan_dhcp_ra } = c.kind else {
        return err(E_PERM);
    };
    if len == 0 || len > 512 {
        return err(E_INVAL);
    }
    if !user_range(buf_ptr, len) || !user_range(addr_ptr, 8) {
        return err(E_FAULT);
    }
    let mut addr = [0u8; 8];
    if let Err(e) = crate::uaccess::from_user(addr_ptr, &mut addr) {
        return err(e);
    }
    let dst_ip = [addr[0], addr[1], addr[2], addr[3]];
    let dst_port = u16::from_be_bytes([addr[4], addr[5]]);
    let vlan_id = u16::from_be_bytes([addr[6], addr[7]]);
    if dst_port == 0 {
        return err(E_INVAL);
    }
    if lan_dhcp_ra {
        if dst_port != 68 && dst_port != 546 {
            return err(E_PERM);
        }
        if dst_ip != [255, 255, 255, 255] && ip_class(dst_ip) != Some(1) {
            return err(E_PERM);
        }
        if vlan_id > 4094 {
            return err(E_INVAL);
        }
    } else if sock_port == 51821 {
        if classes == 0
            || matches!(egress, crate::afriwall::EgressPolicy::Offline)
            || dst_ip == [0; 4]
        {
            return err(E_PERM);
        }
        let is_bcast = dst_port == 51821
            && (dst_ip == [255, 255, 255, 255] || crate::virtio::is_lan_directed_broadcast(dst_ip));
        if !is_bcast
            && (ip_class(dst_ip).is_none()
                || !net_egress_allowed(classes, egress, dst_ip, dst_port, crate::afriwall::PROTO_UDP))
        {
            return err(E_PERM);
        }
    } else {
        if ip_class(dst_ip).is_none() {
            return err(E_PERM);
        }
        if classes != 0 && !net_egress_allowed(classes, egress, dst_ip, dst_port, crate::afriwall::PROTO_UDP) {
            return err(E_PERM);
        }
    }
    let n = len as usize;
    // SAFETY: single core; NET_BUF is this call's alone.
    let kbuf = unsafe { &mut *core::ptr::addr_of_mut!(NET_BUF) };
    if let Err(e) = crate::uaccess::from_user(buf_ptr, &mut kbuf[..n]) {
        return err(e);
    }
    if srv_poll_ctrlc() {
        return err(E_CANCELED);
    }
    if lan_dhcp_ra {
        return match srv_wait(|| crate::virtio::srv_udp_send_lan_vlan(id, dst_ip, dst_port, vlan_id, &kbuf[..n])) {
            Ok(sent) => sent as u64,
            Err(e) => err(e as i64),
        };
    }
    match srv_wait(|| crate::virtio::srv_udp_send_to(id, dst_ip, dst_port, &kbuf[..n])) {
        Ok(sent) => sent as u64,
        Err(e) => err(e as i64),
    }
}

fn lan_ra_send(pid: usize, h: u64, vlan_id: u64, ra_ptr: u64, ra_len: u64) -> u64 {
    if let Err(e) = net_dhcp_ra_handle(pid, h) {
        return err(e);
    }
    if vlan_id > 4094 || ra_len < 16 || ra_len > 512 {
        return err(E_INVAL);
    }
    if !user_range(ra_ptr, ra_len) {
        return err(E_FAULT);
    }
    let n = ra_len as usize;
    let mut kbuf = [0u8; 512];
    if let Err(e) = crate::uaccess::from_user(ra_ptr, &mut kbuf[..n]) {
        return err(e);
    }
    if kbuf[0] != 134 || kbuf[1] != 0 {
        return err(E_INVAL);
    }
    match on_net(|| crate::virtio::srv_send_icmpv6_ra(vlan_id as u16, &kbuf[..n])) {
        Ok(()) => 0,
        Err(e) => err(e as i64),
    }
}

fn lan_pd_get(pid: usize, h: u64, out_ptr: u64) -> u64 {
    if let Err(e) = net_dhcp_ra_handle(pid, h) {
        return err(e);
    }
    if !user_range(out_ptr, 24) || !crate::uaccess::user_pages_ok(out_ptr, 24, true) {
        return err(E_FAULT);
    }
    let (prefix, pd_len, active, dns_ip) = crate::virtio::afrilink_lan_pd_info();
    let mut out = [0u8; 24];
    out[..16].copy_from_slice(&prefix);
    out[16] = pd_len;
    out[17] = u8::from(active);
    out[20..24].copy_from_slice(&dns_ip);
    match crate::uaccess::to_user(out_ptr, &out) {
        Ok(()) => 0,
        Err(e) => err(e),
    }
}

fn vfs_scope_handle(pid: usize, h: u64) -> Result<crate::vfs::ScopeKind, i64> {
    let c = procs()[pid].caps.get(h as usize).copied().filter(|c| c.valid).ok_or(E_BADHANDLE)?;
    let Kind::VfsScope { scope } = c.kind else { return Err(E_PERM) };
    if c.rights & R_READ == 0 {
        return Err(E_PERM);
    }
    Ok(scope)
}

fn vfs_scope_write_handle(pid: usize, h: u64) -> Result<crate::vfs::ScopeKind, i64> {
    let c = procs()[pid].caps.get(h as usize).copied().filter(|c| c.valid).ok_or(E_BADHANDLE)?;
    let Kind::VfsScope { scope } = c.kind else { return Err(E_PERM) };
    if c.rights & R_WRITE == 0 {
        return Err(E_PERM);
    }
    Ok(scope)
}

fn map_scope_err(e: crate::vfs::ScopeErr) -> i64 {
    match e {
        crate::vfs::ScopeErr::Inval => E_INVAL,
        crate::vfs::ScopeErr::NoEnt => E_NOENT,
        crate::vfs::ScopeErr::NotFile => E_NOTFILE,
        crate::vfs::ScopeErr::NotEmpty => E_NOTEMPTY,
        crate::vfs::ScopeErr::RoFs => E_ROFS,
        crate::vfs::ScopeErr::NoSpc => E_NOSPC,
        crate::vfs::ScopeErr::Io => E_IO,
    }
}

/// Run a synchronous VFS scope operation on the 64 KiB `NET_STACK_MEM` with interrupts open (`IF=1`)
/// so NVMe CoW writes/flushes sleep on MSI-X and never mask the APIC tick past 50 ms.
fn on_vfs<R>(f: impl FnOnce() -> R) -> R {
    on_net(|| {
        crate::cpu::sti();
        let r = f();
        crate::cpu::cli();
        r
    })
}

fn vfs_stat(pid: usize, h: u64, rel_ptr: u64, rel_len: u64, size_out_ptr: u64) -> u64 {
    let scope = match vfs_scope_handle(pid, h) {
        Ok(s) => s,
        Err(e) => return err(e),
    };
    if rel_len == 0 || rel_len > 128 {
        return err(E_INVAL);
    }
    if !user_range(rel_ptr, rel_len)
        || !user_range(size_out_ptr, 8)
        || !crate::uaccess::user_pages_ok(size_out_ptr, 8, true)
    {
        return err(E_FAULT);
    }
    let mut rb = [0u8; 128];
    let n = rel_len as usize;
    if let Err(e) = crate::uaccess::from_user(rel_ptr, &mut rb[..n]) {
        return err(e);
    }
    let Ok(rel) = core::str::from_utf8(&rb[..n]) else {
        return err(E_INVAL);
    };
    match on_vfs(|| crate::vfs::scope_stat(scope, rel)) {
        Ok(sz) => match crate::uaccess::to_user(size_out_ptr, &sz.to_le_bytes()) {
            Ok(()) => 0,
            Err(e) => err(e),
        },
        Err(e) => err(map_scope_err(e)),
    }
}

fn vfs_read(pid: usize, h: u64, rel_ptr: u64, rel_len: u64, offset: u64, buf_ptr: u64, cap: u64) -> u64 {
    let scope = match vfs_scope_handle(pid, h) {
        Ok(s) => s,
        Err(e) => return err(e),
    };
    if rel_len == 0 || rel_len > 128 || cap == 0 || cap > 4096 {
        return err(E_INVAL);
    }
    if !user_range(rel_ptr, rel_len)
        || !user_range(buf_ptr, cap)
        || !crate::uaccess::user_pages_ok(buf_ptr, cap, true)
    {
        return err(E_FAULT);
    }
    let mut rb = [0u8; 128];
    let n = rel_len as usize;
    if let Err(e) = crate::uaccess::from_user(rel_ptr, &mut rb[..n]) {
        return err(e);
    }
    let Ok(rel) = core::str::from_utf8(&rb[..n]) else {
        return err(E_INVAL);
    };
    // SAFETY: single core; VFS_IO_BUF is used synchronously inside this call.
    let kbuf = unsafe { &mut *core::ptr::addr_of_mut!(VFS_IO_BUF) };
    let want = cap as usize;
    match on_vfs(|| crate::vfs::scope_read_at(scope, rel, offset, &mut kbuf[..want])) {
        Ok(got) => {
            if got == 0 {
                return 0;
            }
            match crate::uaccess::to_user(buf_ptr, &kbuf[..got]) {
                Ok(()) => got as u64,
                Err(e) => err(e),
            }
        }
        Err(e) => err(map_scope_err(e)),
    }
}

fn vfs_write_at(pid: usize, h: u64, rel_ptr: u64, rel_len: u64, offset: u64, buf_ptr: u64, len: u64) -> u64 {
    let scope = match vfs_scope_write_handle(pid, h) {
        Ok(s) => s,
        Err(e) => return err(e),
    };
    if rel_len == 0 || rel_len > 128 || len > 4096 {
        return err(E_INVAL);
    }
    if !user_range(rel_ptr, rel_len) || (len > 0 && !user_range(buf_ptr, len)) {
        return err(E_FAULT);
    }
    let mut rb = [0u8; 128];
    let n = rel_len as usize;
    if let Err(e) = crate::uaccess::from_user(rel_ptr, &mut rb[..n]) {
        return err(e);
    }
    let Ok(rel) = core::str::from_utf8(&rb[..n]) else {
        return err(E_INVAL);
    };
    let dlen = len as usize;
    // SAFETY: single core; VFS_IO_BUF is used synchronously inside this call.
    let kbuf = unsafe { &mut *core::ptr::addr_of_mut!(VFS_IO_BUF) };
    if dlen > 0 {
        if let Err(e) = crate::uaccess::from_user(buf_ptr, &mut kbuf[..dlen]) {
            return err(e);
        }
    }
    match on_vfs(|| crate::vfs::scope_write_at(scope, rel, offset, &kbuf[..dlen])) {
        Ok(wrote) => wrote as u64,
        Err(e) => err(map_scope_err(e)),
    }
}

fn vfs_delete(pid: usize, h: u64, rel_ptr: u64, rel_len: u64) -> u64 {
    let scope = match vfs_scope_write_handle(pid, h) {
        Ok(s) => s,
        Err(e) => return err(e),
    };
    if rel_len == 0 || rel_len > 128 {
        return err(E_INVAL);
    }
    if !user_range(rel_ptr, rel_len) {
        return err(E_FAULT);
    }
    let mut rb = [0u8; 128];
    let n = rel_len as usize;
    if let Err(e) = crate::uaccess::from_user(rel_ptr, &mut rb[..n]) {
        return err(e);
    }
    let Ok(rel) = core::str::from_utf8(&rb[..n]) else {
        return err(E_INVAL);
    };
    match on_vfs(|| crate::vfs::scope_delete(scope, rel)) {
        Ok(()) => 0,
        Err(e) => err(map_scope_err(e)),
    }
}

fn vfs_list(pid: usize, h: u64, rel_ptr: u64, rel_len: u64, out_ptr: u64, cap: u64) -> u64 {
    let scope = match vfs_scope_handle(pid, h) {
        Ok(s) => s,
        Err(e) => return err(e),
    };
    if matches!(
        scope,
        crate::vfs::ScopeKind::TlsKeys
            | crate::vfs::ScopeKind::MailKeys
            | crate::vfs::ScopeKind::Relay
            | crate::vfs::ScopeKind::ClusterKeys
            | crate::vfs::ScopeKind::ClusterKeysWrite
    ) {
        return err(E_PERM);
    }
    if rel_len > 128 || cap == 0 || cap > 4096 {
        return err(E_INVAL);
    }
    if (rel_len > 0 && !user_range(rel_ptr, rel_len))
        || !user_range(out_ptr, cap)
        || !crate::uaccess::user_pages_ok(out_ptr, cap, true)
    {
        return err(E_FAULT);
    }
    let mut rb = [0u8; 128];
    let rel = if rel_len == 0 {
        ""
    } else {
        let n = rel_len as usize;
        if let Err(e) = crate::uaccess::from_user(rel_ptr, &mut rb[..n]) {
            return err(e);
        }
        let Ok(s) = core::str::from_utf8(&rb[..n]) else {
            return err(E_INVAL);
        };
        s
    };
    // SAFETY: single core; VFS_IO_BUF is used synchronously inside this call.
    let kbuf = unsafe { &mut *core::ptr::addr_of_mut!(VFS_IO_BUF) };
    let want = cap as usize;
    match on_vfs(|| crate::vfs::scope_list(scope, rel, &mut kbuf[..want])) {
        Ok(got) => {
            if got == 0 {
                return 0;
            }
            match crate::uaccess::to_user(out_ptr, &kbuf[..got]) {
                Ok(()) => got as u64,
                Err(e) => err(e),
            }
        }
        Err(e) => err(map_scope_err(e)),
    }
}

fn net_local_ip(pid: usize, h: u64, out_ptr: u64) -> u64 {
    let c = match procs()[pid].caps.get(h as usize).copied().filter(|c| c.valid) {
        Some(v) => v,
        None => return err(E_BADHANDLE),
    };
    if !matches!(c.kind, Kind::Net { .. }) || (c.rights & R_READ) == 0 {
        return err(E_PERM);
    }
    if !user_range(out_ptr, 16) || !crate::uaccess::user_pages_ok(out_ptr, 16, true) {
        return err(E_FAULT);
    }
    let (ip, mask, gw, flags) = crate::virtio::net_local_ip_info();
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&ip);
    out[4..8].copy_from_slice(&mask);
    out[8..12].copy_from_slice(&gw);
    out[12..16].copy_from_slice(&flags.to_le_bytes());
    match crate::uaccess::to_user(out_ptr, &out) {
        Ok(()) => 0,
        Err(e) => err(e),
    }
}

fn vfs_mkdir(pid: usize, h: u64, rel_ptr: u64, rel_len: u64) -> u64 {
    let scope = match vfs_scope_write_handle(pid, h) {
        Ok(s) => s,
        Err(e) => return err(e),
    };
    if rel_len == 0 || rel_len > 128 {
        return err(E_INVAL);
    }
    if !user_range(rel_ptr, rel_len) {
        return err(E_FAULT);
    }
    let mut rb = [0u8; 128];
    let n = rel_len as usize;
    if let Err(e) = crate::uaccess::from_user(rel_ptr, &mut rb[..n]) {
        return err(e);
    }
    let Ok(rel) = core::str::from_utf8(&rb[..n]) else {
        return err(E_INVAL);
    };
    match on_vfs(|| crate::vfs::scope_mkdir(scope, rel)) {
        Ok(()) => 0,
        Err(e) => err(map_scope_err(e)),
    }
}

fn vfs_rename(pid: usize, h: u64, old_ptr: u64, old_len: u64, new_ptr: u64, new_len: u64) -> u64 {
    let scope = match vfs_scope_write_handle(pid, h) {
        Ok(s) => s,
        Err(e) => return err(e),
    };
    if old_len == 0 || old_len > 128 || new_len == 0 || new_len > 128 {
        return err(E_INVAL);
    }
    if !user_range(old_ptr, old_len) || !user_range(new_ptr, new_len) {
        return err(E_FAULT);
    }
    let (mut ob, mut nb) = ([0u8; 128], [0u8; 128]);
    let (on, nn) = (old_len as usize, new_len as usize);
    if let Err(e) = crate::uaccess::from_user(old_ptr, &mut ob[..on]) {
        return err(e);
    }
    if let Err(e) = crate::uaccess::from_user(new_ptr, &mut nb[..nn]) {
        return err(e);
    }
    let (Ok(old_rel), Ok(new_rel)) = (core::str::from_utf8(&ob[..on]), core::str::from_utf8(&nb[..nn])) else {
        return err(E_INVAL);
    };
    match on_vfs(|| crate::vfs::scope_rename(scope, old_rel, new_rel)) {
        Ok(()) => 0,
        Err(e) => err(map_scope_err(e)),
    }
}

fn vfs_statfs(pid: usize, h: u64, out_ptr: u64) -> u64 {
    let scope = match vfs_scope_handle(pid, h) {
        Ok(s) => s,
        Err(e) => return err(e),
    };
    if !user_range(out_ptr, 16) || !crate::uaccess::user_pages_ok(out_ptr, 16, true) {
        return err(E_FAULT);
    }
    match on_vfs(|| crate::vfs::scope_statfs(scope)) {
        Ok((area_blocks, free_blocks)) => {
            let mut out = [0u8; 16];
            out[0..8].copy_from_slice(&area_blocks.to_le_bytes());
            out[8..16].copy_from_slice(&free_blocks.to_le_bytes());
            match crate::uaccess::to_user(out_ptr, &out) {
                Ok(()) => 0,
                Err(e) => err(e),
            }
        }
        Err(e) => err(map_scope_err(e)),
    }
}

struct GateJob {
    caller_pid: usize,
    resp_ptr: u64,
    resp_cap: usize,
    bridge_slot: usize,
    foreign_slot: usize,
    deadline_ns: u64,
    stdout_buf: alloc::vec::Vec<u8>,
    out_prefix: [u8; 14],
    out_prefix_len: u8,
    out_mode: u8,
    out_hi: Option<u8>,
    diag_buf: [u8; 128],
    diag_len: u8,
    out2_buf: [u8; 128],
    out2_len: u8,
    out2_hi: Option<u8>,
}

impl GateJob {
    fn push_diag(&mut self, c: u8) {
        let idx = self.diag_len as usize;
        if idx < self.diag_buf.len() {
            self.diag_buf[idx] = c;
            self.diag_len += 1;
        }
    }

    fn push_putc(&mut self, c: u8) {
        if c == b'\n' {
            self.out_mode = 0;
            self.out_prefix_len = 0;
            self.out_hi = None;
            self.out2_hi = None;
            return;
        }
        match self.out_mode {
            0 => {
                let idx = self.out_prefix_len as usize;
                self.out_prefix[idx] = c;
                self.out_prefix_len += 1;
                let pfx = &self.out_prefix[..self.out_prefix_len as usize];
                if !b"[daraja] out1 ".starts_with(pfx) && !b"[daraja] out2 ".starts_with(pfx) {
                    self.out_mode = 2;
                    self.diag_len = 0;
                    for i in 0..self.out_prefix_len as usize {
                        let b = self.out_prefix[i];
                        self.push_diag(b);
                    }
                } else if self.out_prefix_len as usize == self.out_prefix.len() {
                    if pfx == b"[daraja] out1 " {
                        self.out_mode = 1;
                        self.out_hi = None;
                    } else {
                        self.out_mode = 3;
                        self.out2_hi = None;
                    }
                }
            }
            1 | 3 => {
                let nib = match c {
                    b'0'..=b'9' => c - b'0',
                    b'a'..=b'f' => c - b'a' + 10,
                    b'A'..=b'F' => c - b'A' + 10,
                    _ => {
                        self.out_mode = 2;
                        return;
                    }
                };
                if self.out_mode == 1 {
                    match self.out_hi.take() {
                        None => self.out_hi = Some(nib),
                        Some(hi) => {
                            if self.stdout_buf.len() < self.resp_cap {
                                self.stdout_buf.push((hi << 4) | nib);
                            }
                        }
                    }
                } else {
                    match self.out2_hi.take() {
                        None => self.out2_hi = Some(nib),
                        Some(hi) => {
                            let idx = self.out2_len as usize;
                            if idx < self.out2_buf.len() {
                                self.out2_buf[idx] = (hi << 4) | nib;
                                self.out2_len += 1;
                            }
                        }
                    }
                }
            }
            _ => self.push_diag(c),
        }
    }
}

static mut GATE_JOB: Option<alloc::boxed::Box<GateJob>> = None;
static mut DEFERRED_KSTACK: usize = usize::MAX;

#[cold]
#[inline(never)]
fn free_deferred_kstack_slow(skip: usize) {
    // SAFETY: single core, trap handler with interrupts masked.
    unsafe {
        let s = *core::ptr::addr_of!(DEFERRED_KSTACK);
        if s != usize::MAX && s != skip {
            *core::ptr::addr_of_mut!(DEFERRED_KSTACK) = usize::MAX;
            release_kstack(s);
        }
    }
}

#[inline(always)]
fn free_deferred_kstack(skip: usize) {
    // SAFETY: single core, trap handler with interrupts masked.
    if unsafe { *core::ptr::addr_of!(DEFERRED_KSTACK) != usize::MAX } {
        free_deferred_kstack_slow(skip);
    }
}

fn gate_capture_putc(pid: usize, c: u8) -> bool {
    // SAFETY: single core, trap handler with interrupts masked.
    if let Some(job) = unsafe { (*core::ptr::addr_of_mut!(GATE_JOB)).as_mut() } {
        if job.bridge_slot == pid {
            job.push_putc(c);
            return true;
        }
    }
    false
}

fn gate_finish(cur: usize, timed_out: bool) {
    free_deferred_kstack(cur);
    // SAFETY: single core, trap handler with interrupts masked.
    let Some(mut job) = (unsafe { (*core::ptr::addr_of_mut!(GATE_JOB)).take() }) else {
        return;
    };
    let caller_pid = job.caller_pid;
    let bs = job.bridge_slot;
    let fs = job.foreign_slot;
    let caller_root = procs()[caller_pid].root;
    if !timed_out && job.stdout_buf.is_empty() {
        let dlen = (job.diag_len as usize).min(job.diag_buf.len());
        let diag = core::str::from_utf8(&job.diag_buf[..dlen]).unwrap_or("");
        let e2len = (job.out2_len as usize).min(job.out2_buf.len());
        let err2 = core::str::from_utf8(&job.out2_buf[..e2len]).unwrap_or("");
        crate::uart::print_private(
            "a private program",
            format_args!("[afrigate] P{} ended with empty stdout (diag=\"{}\", err2=\"{}\")\n", bs, diag, err2),
        );
    }

    tls_clear();
    mmu::switch_to(caller_root);

    let rax_val = if timed_out {
        err(E_WOULDBLOCK)
    } else {
        let copy_len = job.stdout_buf.len().min(job.resp_cap);
        if copy_len > 0 {
            match crate::uaccess::to_user(job.resp_ptr, &job.stdout_buf[..copy_len]) {
                Ok(()) => copy_len as u64,
                Err(e) => err(e),
            }
        } else {
            0
        }
    };
    procs()[caller_pid].frame.rax = rax_val;
    wd_block(caller_pid, false);
    procs()[caller_pid].state = State::Runnable;

    for slot in [fs, bs] {
        let p = &mut procs()[slot];
        if p.state != State::Free {
            if p.root != 0 {
                mmu::free_space(p.root);
            }
            VMO_RESERVED.fetch_sub(p.vmo_pages as usize, Ordering::Relaxed);
        }
        *p = FREE;
        if slot == cur {
            // Delay KSTACK deallocation until after this trap exits via iretq.
            // SAFETY: single core, interrupts masked.
            unsafe { *core::ptr::addr_of_mut!(DEFERRED_KSTACK) = slot };
        } else {
            release_kstack(slot);
        }
        crate::foreign::forget(slot);
    }

    crate::drbg::wipe(&mut job.stdout_buf);
    crate::drbg::wipe(&mut job.out_prefix);
    crate::drbg::wipe(&mut job.diag_buf);
    crate::drbg::wipe(&mut job.out2_buf);
    drop(job);

    if cur != bs && cur != fs && procs()[cur].state != State::Free && procs()[cur].root != 0 {
        mmu::switch_to(procs()[cur].root);
    }
}

fn gate_tick(cur: usize, f: &mut TrapFrame) -> bool {
    // SAFETY: single core, trap handler with interrupts masked.
    let expired = match unsafe { (*core::ptr::addr_of!(GATE_JOB)).as_deref() } {
        Some(job) => crate::timer::monotonic_ns() >= job.deadline_ns || srv_poll_ctrlc(),
        None => return false,
    };
    if !expired {
        return false;
    }
    gate_finish(cur, true);
    switch(f);
    true
}

fn push_hex8(out: &mut alloc::vec::Vec<u8>, v: u32) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for s in (0..8).rev() {
        out.push(HEX[((v >> (s * 4)) & 0xF) as usize]);
    }
}

fn push_cpio_file(out: &mut alloc::vec::Vec<u8>, ino: u32, name: &[u8], data: &[u8]) {
    out.extend_from_slice(b"070701");
    let nsize = (name.len() + 1) as u32;
    let fields = [ino, 0o100644u32, 0, 0, 1, 0, data.len() as u32, 0, 0, 0, 0, nsize, 0];
    for val in fields {
        push_hex8(out, val);
    }
    out.extend_from_slice(name);
    out.push(0);
    while out.len() % 4 != 0 {
        out.push(0);
    }
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

#[inline(never)]
fn afrigate_spawn_bundle(
    cell_bytes: &[u8],
    env_slice: &[u8],
    body_slice: &[u8],
    ino: u64,
    size: usize,
) -> Result<(usize, usize), i64> {
    let mut app = [0u8; 32];
    let clen = cell_bytes.len().min(32);
    app[..clen].copy_from_slice(&cell_bytes[..clen]);
    let scope = crate::vfs::ScopeKind::AppWork { app, app_len: clen as u8 };
    on_net(|| {
        let mut prefix = alloc::vec::Vec::with_capacity(env_slice.len() + body_slice.len() + 280);
        push_cpio_file(&mut prefix, 0xFFFF_0001, b"daraja/env", env_slice);
        push_cpio_file(&mut prefix, 0xFFFF_0002, b"daraja/stdin", body_slice);

        #[cfg(feature = "compat0")]
        let bridge_slice: &[u8] = crate::foreign::bridge_bin();
        #[cfg(not(feature = "compat0"))]
        let mut bridge_owned = on_vfs(|| crate::vfs::read_system_bridge_bin());
        #[cfg(not(feature = "compat0"))]
        let Some(ref bridge_vec) = bridge_owned else {
            crate::kprintln!("[afrigate] /system/daraja-linux.bin missing or unreadable");
            crate::drbg::wipe(&mut prefix);
            return Err(E_NOENT);
        };
        #[cfg(not(feature = "compat0"))]
        let bridge_slice: &[u8] = bridge_vec.as_slice();

        let spawned = spawn_pair_bundle(
            bridge_slice,
            PERS_LINUX_X86_64,
            Grant::BundleVfs { prefix: &prefix, ino, size },
            Some(scope),
        );
        crate::drbg::wipe(&mut prefix);
        #[cfg(not(feature = "compat0"))]
        if let Some(ref mut bv) = bridge_owned {
            crate::drbg::wipe(bv);
        }
        match spawned {
            Some(pair) => Ok(pair),
            None => {
                crate::kprintln!("[afrigate] spawn_pair_bundle failed (E_NOMEM)");
                Err(E_NOMEM)
            }
        }
    })
}

#[inline(never)]
fn install_gate_job(
    caller_pid: usize,
    resp_ptr: u64,
    resp_cap: usize,
    bridge_slot: usize,
    foreign_slot: usize,
    deadline_ns: u64,
) {
    let job = alloc::boxed::Box::new(GateJob {
        caller_pid,
        resp_ptr,
        resp_cap,
        bridge_slot,
        foreign_slot,
        deadline_ns,
        stdout_buf: alloc::vec::Vec::new(),
        out_prefix: [0u8; 14],
        out_prefix_len: 0,
        out_mode: 0,
        out_hi: None,
        diag_buf: [0u8; 128],
        diag_len: 0,
        out2_buf: [0u8; 128],
        out2_len: 0,
        out2_hi: None,
    });
    // SAFETY: single core, interrupts masked.
    unsafe { *core::ptr::addr_of_mut!(GATE_JOB) = Some(job) };
}

/// Non-reentrant `SYS_AFRIGATE_CALL` (`95`): returns `(yielded, rax_if_immediate)`.
#[inline(never)]
fn afrigate_call(
    pid: usize,
    f: &mut TrapFrame,
    gate_h: u64,
    req_ptr: u64,
    req_len: u64,
    resp_ptr: u64,
    resp_cap: u64,
    timeout_ms: u64,
) -> (bool, u64) {
    let Some(c) = procs()[pid].caps.get(gate_h as usize).copied().filter(|c| c.valid) else {
        return (false, err(E_BADHANDLE));
    };
    if c.kind != Kind::GateSpawn || c.rights & R_EXECUTE == 0 {
        return (false, err(E_PERM));
    }
    if req_len < 12 || req_len > 8192 || resp_cap == 0 || resp_cap > 16384 {
        return (false, err(E_INVAL));
    }
    if !user_range(req_ptr, req_len)
        || !user_range(resp_ptr, resp_cap)
        || !crate::uaccess::user_pages_ok(resp_ptr, resp_cap, true)
    {
        return (false, err(E_FAULT));
    }
    let mut req_buf = alloc::vec![0u8; req_len as usize];
    if let Err(e) = crate::uaccess::from_user(req_ptr, &mut req_buf) {
        crate::drbg::wipe(&mut req_buf);
        return (false, err(e));
    }
    if &req_buf[0..4] != b"AG01" || req_buf[5] != 0 {
        crate::drbg::wipe(&mut req_buf);
        return (false, err(E_INVAL));
    }
    let cell_len = req_buf[4] as usize;
    let env_len = u16::from_le_bytes([req_buf[6], req_buf[7]]) as usize;
    let body_len = u32::from_le_bytes([req_buf[8], req_buf[9], req_buf[10], req_buf[11]]) as usize;
    if !(1..=32).contains(&cell_len)
        || env_len > 2048
        || body_len > 4096
        || 12usize.checked_add(cell_len).and_then(|x| x.checked_add(env_len)).and_then(|x| x.checked_add(body_len)) != Some(req_buf.len())
    {
        crate::drbg::wipe(&mut req_buf);
        return (false, err(E_INVAL));
    }
    let cell_bytes = &req_buf[12..12 + cell_len];
    if !crate::vfs::valid_app_name(cell_bytes) {
        crate::drbg::wipe(&mut req_buf);
        return (false, err(E_INVAL));
    }
    let Ok(cell_str) = core::str::from_utf8(cell_bytes) else {
        crate::drbg::wipe(&mut req_buf);
        return (false, err(E_INVAL));
    };

    let cell_art = match on_vfs(|| crate::vfs::app_cell_info(cell_str)) {
        Ok(k) => k,
        Err(e) => {
            let ke = map_scope_err(e);
            if ke != E_NOENT {
                crate::kprintln!("[afrigate] app_cell_info('{}') err={}", cell_str, ke);
            }
            crate::drbg::wipe(&mut req_buf);
            return (false, err(ke));
        }
    };
    let clamped_ms = timeout_ms.clamp(1, 5000);

    match cell_art {
        crate::vfs::AppCellInfo::Nia(mut bytes) => {
            let mut out = alloc::vec::Vec::new();
            let run_res = on_vfs(|| crate::nia::run_gate_cell(&bytes, clamped_ms, &mut out));
            crate::drbg::wipe(&mut bytes);
            crate::drbg::wipe(&mut req_buf);
            let r = match run_res {
                Ok(()) => {
                    let n = out.len().min(resp_cap as usize);
                    match crate::uaccess::to_user(resp_ptr, &out[..n]) {
                        Ok(()) => n as u64,
                        Err(e) => err(e),
                    }
                }
                Err(e) => err(e),
            };
            crate::drbg::wipe(&mut out);
            (false, r)
        }
        crate::vfs::AppCellInfo::Bundle { ino, size } => {
            free_deferred_kstack(pid);
            // SAFETY: single core, trap handler with interrupts masked.
            if crate::foreign::pair().is_some() || unsafe { (*core::ptr::addr_of!(GATE_JOB)).is_some() } {
                crate::drbg::wipe(&mut req_buf);
                return (false, err(E_WOULDBLOCK));
            }
            let env_slice = &req_buf[12 + cell_len..12 + cell_len + env_len];
            let body_slice = &req_buf[12 + cell_len + env_len..];
            let spawned = afrigate_spawn_bundle(cell_bytes, env_slice, body_slice, ino, size);
            crate::drbg::wipe(&mut req_buf);
            let (bs, fs) = match spawned {
                Ok(pair) => pair,
                Err(e) => return (false, err(e)),
            };
            let deadline_ns = crate::timer::monotonic_ns().saturating_add(clamped_ms.saturating_mul(1_000_000));
            install_gate_job(pid, resp_ptr, resp_cap as usize, bs, fs, deadline_ns);
            check_kstack_canary(pid, "afrigate_call");
            wd_block(pid, true);
            procs()[pid].state = State::WaitGate;
            switch(f);
            (true, 0)
        }
    }
}
/// The handle `h` of process `pid`, if it is a `kind` handle with READ: E_BADHANDLE for an empty or out-of-range
/// slot, E_PERM for another kind or a missing right (AFR-0001 7.6, calls 77 and 78).
fn read_handle(pid: usize, h: u64, kind: Kind) -> Result<(), i64> {
    let c = procs()[pid].caps.get(h as usize).copied().filter(|c| c.valid).ok_or(E_BADHANDLE)?;
    if c.kind != kind || c.rights & R_READ == 0 {
        return Err(E_PERM);
    }
    Ok(())
}

/// `random_fill(random h, ptr, len)` (call 77): `len` (1 to 256) bytes of the DRBG's secret output, through the
/// uaccess door. Fails closed: with no healthy strong source the call is E_NOSOURCE and the caller's buffer is not
/// touched. 256 bytes is below the DRBG's per-request cap, so one call is one request.
fn random_fill(pid: usize, h: u64, ptr: u64, len: u64) -> u64 {
    if let Err(e) = read_handle(pid, h, Kind::Random) {
        return err(e);
    }
    if len == 0 || len > 256 {
        return err(E_INVAL);
    }
    if !user_range(ptr, len) {
        return err(E_FAULT);
    }
    let mut buf = [0u8; 256];
    let n = len as usize;
    if crate::rng::fill_secret(&mut buf[..n]).is_err() {
        // a fill that failed part way may have left secret bytes: wiped before the refusal (the architect, 22 Nov)
        crate::drbg::wipe(&mut buf);
        return err(E_NOSOURCE);
    }
    let r = crate::uaccess::to_user(ptr, &buf[..n]);
    // the bytes are the process's now; the kernel keeps no copy. drbg::wipe (volatile writes and a fence), not fill:
    // a fill of a buffer about to die may be removed by the compiler
    crate::drbg::wipe(&mut buf);
    match r {
        Ok(()) => 0,
        Err(e) => err(e),
    }
}

/// The real-time clock before this date is taken as never set (flag bit 0 of `time_now`): 2026-01-01 00:00:00 UTC.
const CLOCK_SET_AFTER: u64 = 1_767_225_600;

/// `time_now(time h, ptr)` (call 78): 16 bytes, little-endian: seconds since 1970-01-01 UTC (u64), nanoseconds (u32,
/// 0: the CMOS clock counts seconds), flags (u32; bit 0: the clock reads before 2026 or does not answer, so it is not
/// to be trusted for dates such as a certificate's).
fn time_now(pid: usize, h: u64, ptr: u64) -> u64 {
    if let Err(e) = read_handle(pid, h, Kind::Time) {
        return err(e);
    }
    if !user_range(ptr, 16) {
        return err(E_FAULT);
    }
    let secs = crate::cmos::epoch();
    let flags: u32 = if secs < CLOCK_SET_AFTER { 1 } else { 0 };
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&secs.to_le_bytes());
    out[12..16].copy_from_slice(&flags.to_le_bytes());
    match crate::uaccess::to_user(ptr, &out) {
        Ok(()) => 0,
        Err(e) => err(e),
    }
}

/// `rt3test` (suite pc-rt3, the test rig only): the ring-3 program `rt3` with a RANDOM handle (0), a TIME handle (1)
/// and a NET handle (2, the wrong kind for both calls). Prints the frames check after.
pub fn rt_test() {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        crate::kprintln!("[rt3] refused: only the test rig (fw_cfg opt/afrisovera/test-grants) may grant RANDOM and TIME");
        return;
    }
    let frames0 = frame::used_frames();
    let grants = [Grant::Random, Grant::Time, Grant::Net { classes: 0b0010, listen_ports: [0, 0, 0, 0], udp_port: 0 }];
    if spawn_with(code(Prog::Rt3), &[], &grants, false).is_none() {
        crate::kprintln!("[rt3] could not spawn the program");
        let _ = run_all();
        return;
    }
    crate::kprintln!("[rt3] host time now {} (the CMOS clock)", crate::cmos::epoch());
    let ended = run_all();
    let frames1 = frame::used_frames();
    crate::kprintln!(
        "[rt3] {} ended; frames in use {} before and {} after ({})",
        ended,
        frames0,
        frames1,
        if frames0 == frames1 { "ok" } else { "WRONG" }
    );
}

/// Dira (S4, pc/dira_proc.rs): the program with a CELL handle titled "Dira (built-in)" in the window mode, and a NET
/// handle for classes 0 to 2 (3 too under the test rig's flag), preemptible (so Close anyway can stop it), with its
/// start block and, for `dira file`, the store file.
pub fn spawn_dira(code: &[u8], window: bool, arg: &[u8], file: Option<&[u8]>) -> Option<usize> {
    let mut classes = 0b1_0111;
    let rig = crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants");
    if rig {
        classes |= 0b1000;
    }
    // AFR-0001 7.6's spawn table: CELL, NET, RANDOM, TIME (RANDOM and TIME for TLS, M2; unused by Dira until then)
    let all = [
        Grant::Cell { title: b"Dira (built-in)" },
        Grant::Net { classes, listen_ports: [0, 0, 0, 0], udp_port: 0 },
        Grant::Random,
        Grant::Time,
    ];
    let grants: &[Grant] = if window { &all } else { &all[1..] };
    // mode: bit 0 text, bit 1 the test rig (Dira's two test addresses work only then)
    let (mask_persona, mask_seed) = crate::afrivpn::mask_state();
    let start = Start { mode: if window { 0 } else { 1 } | if rig { 2 } else { 0 }, arg, file, mask_persona, mask_seed };
    spawn_full(code, &[], grants, true, PERS_NATIVE, 0, 0, 0x202, Some(&start))
}

/// Process `pid` ended: any open S3 connections belonging to it are reset at once (7.6).
fn conn_ended(pid: usize) {
    let p = &mut procs()[pid];
    if p.dialing_conn != 0 {
        let id = p.dialing_conn;
        p.dialing_conn = 0;
        if crate::virtio::s3_is_open(id) {
            on_net(|| crate::virtio::s3_reset(id, "its process ended"));
        }
    }
    for c in &mut p.caps {
        if !c.valid {
            continue;
        }
        if let Kind::Conn { id, .. } = c.kind {
            if crate::virtio::s3_is_open(id) {
                on_net(|| crate::virtio::s3_reset(id, "its process ended"));
            }
            *c = NO_CAP;
        }
    }
}

/// Process `pid` ended: close any server TCP listeners, accepted server connections, or UDP sockets it held.
fn srv_ended(pid: usize) {
    let p = &mut procs()[pid];
    for c in &mut p.caps {
        if !c.valid {
            continue;
        }
        match c.kind {
            Kind::TcpListener { id, .. } => {
                on_net(|| crate::virtio::srv_close_listener(id));
                *c = NO_CAP;
            }
            Kind::SrvConn { id } => {
                srv_wait(|| crate::virtio::srv_close_conn(id, true));
                *c = NO_CAP;
            }
            Kind::UdpSock { id, .. } => {
                on_net(|| crate::virtio::srv_close_udp(id));
                *c = NO_CAP;
            }
            _ => {}
        }
    }
}

/// Flush any buffered `SYS_PUTC` line for `pid` atomically.
fn putc_flush(pid: usize) {
    let p = &mut procs()[pid];
    let n = (p.putc_len as usize).min(p.putc_buf.len());
    if n > 0 {
        if let Ok(s) = core::str::from_utf8(&p.putc_buf[..n]) {
            if s.starts_with("[afri-ai] job_ok ") {
                AFRI_AI_JOBS.fetch_add(1, Ordering::Relaxed);
            }
            if p.private {
                crate::uart::print_private("a private program", format_args!("{}\n", s));
            } else {
                crate::kprintln!("{}", s);
            }
        }
        p.putc_len = 0;
    }
}

/// Process `pid` ended (exit, fault, Close anyway): its connection is reset, its window closes, and any parked
/// PageVault slots are volatile-wiped and freed.
fn ended(pid: usize) {
    crate::watchdog::unregister(pid);
    set_bg_workload(pid, false);
    putc_flush(pid);
    conn_ended(pid);
    srv_ended(pid);
    cell_ended(pid);
    bridge_gone(pid); // Daraja: a bridge's foreign process ends with it (AFR-0001 7.7, no orphans)
    // SAFETY: single core, trap handler with interrupts masked.
    if unsafe { (*core::ptr::addr_of!(GATE_JOB)).as_deref().is_some_and(|j| j.bridge_slot == pid) } {
        gate_finish(pid, false);
    }
    vault_purge_pid(pid as u16);
    vault_drop_if_empty();
}

/// `nettest3` (suite pc-net3, the test rig only): the ring-3 programs `net3` (CELL and NET handles, a window titled
/// "nettest3 (test)") and `net3b` (NET only), against scripts/lib/dira-server.py at 192.168.50.1:18086 on QEMU's user
/// network. Prints the frames check.
pub fn net_test() {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        crate::kprintln!("[net3] refused: only the test rig (fw_cfg opt/afrisovera/test-grants) may grant the network");
        return;
    }
    if !crate::desk::shown() {
        crate::kprintln!("[net3] the desk is not showing (open it with: desk)");
        return;
    }
    let frames0 = frame::used_frames();
    let net = Grant::Net { classes: 0b0111, listen_ports: [0, 0, 0, 0], udp_port: 0 };
    let a = spawn_with(code(Prog::Net3), &[], &[Grant::Cell { title: b"nettest3 (test)" }, net], false);
    let b = spawn_with(code(Prog::Net3b), &[], &[net], false);
    // the bad-pointer cases (security engineer's G2 part 3, 15 Nov): net3 aims send and recv at the kernel's canary
    let canary = core::ptr::addr_of_mut!(UPTR_CANARY);
    // SAFETY: single core, shell context; nothing else touches the canary.
    unsafe { canary.write_volatile(*b"G2-CANARY-INTACT") }; // uaccess: the kernel's own canary
    if let Some(slot) = a {
        procs()[slot].frame.rdi = canary as u64;
        crate::kprintln!("[net3] P{} aims at the kernel canary at {:#x}", slot, canary as u64);
    }
    if a.is_none() || b.is_none() {
        crate::kprintln!("[net3] could not spawn the programs");
        let _ = run_all();
        return;
    }
    let ended = run_all();
    // SAFETY: as above; read through the pointer so the check sees memory.
    let c = unsafe { canary.read_volatile() }; // uaccess: the kernel's own canary
    crate::kprintln!("[net3] G2-CANARY {}", if &c == b"G2-CANARY-INTACT" { "intact" } else { "OVERWRITTEN" });
    let frames1 = frame::used_frames();
    crate::kprintln!(
        "[net3] {} ended; frames in use {} before and {} after ({}); a connection open: {}",
        ended,
        frames0,
        frames1,
        if frames0 == frames1 { "ok" } else { "WRONG" },
        crate::virtio::s3_open_count() > 0
    );
}

/// `rt79test` (suite pc-rt79): the ring-3 program `rt79` (no handles; call 79 needs none) and the frames check.
pub fn rt79_test() {
    let frames0 = frame::used_frames();
    if spawn(code(Prog::Rt79), &[], false).is_none() {
        crate::kprintln!("[rt79] could not spawn the program");
        let _ = run_all();
        return;
    }
    let ended = run_all();
    let frames1 = frame::used_frames();
    crate::kprintln!(
        "[rt79] {} ended; frames in use {} before and {} after ({})",
        ended,
        frames0,
        frames1,
        if frames0 == frames1 { "ok" } else { "WRONG" }
    );
}

/// `texttest3` (suite pc-text3, the test rig only): the ring-3 program `text3` with a CELL handle titled
/// "texttest3 (test)": every script row, the box cases and the malformed buffers of call 69. Prints the clusters shown
/// as the box since the window opened (2: the 41-byte cluster and the full pool's last) and the frames check.
pub fn text_test() {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        crate::kprintln!("[text3] refused: only the test rig (fw_cfg opt/afrisovera/test-grants) may grant a cell window");
        return;
    }
    if !crate::desk::shown() {
        crate::kprintln!("[text3] the desk is not showing (open it with: desk)");
        return;
    }
    let frames0 = frame::used_frames();
    if spawn_with(code(Prog::Text3), &[], &[Grant::Cell { title: b"texttest3 (test)" }], true).is_none() {
        crate::kprintln!("[text3] could not spawn the program");
        let _ = run_all();
        return;
    }
    let ended = run_all();
    let frames1 = frame::used_frames();
    crate::kprintln!(
        "[text3] {} ended; boxed {}; frames in use {} before and {} after ({})",
        ended,
        crate::desk::cell_boxed(),
        frames0,
        frames1,
        if frames0 == frames1 { "ok" } else { "WRONG" }
    );
}

/// `celltest3` (suite pc-cell3, the test rig only): run the ring-3 `cell` program with a CELL handle titled
/// "celltest3 (test)", preemptible, with the LAPIC timer running; then a program with no CELL handle that calls
/// cell_open (E_PERM). Prints the longest desk pass the timer ran with interrupts masked, and the frames check.
pub fn cell_test() {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        crate::kprintln!("[cell3] refused: only the test rig (fw_cfg opt/afrisovera/test-grants) may grant a cell window");
        return;
    }
    if !crate::desk::shown() {
        crate::kprintln!("[cell3] the desk is not showing (open it with: desk)");
        return;
    }
    let frames0 = frame::used_frames();
    TICK_MAX_US.store(0, Ordering::Relaxed);
    let a = spawn_with(code(Prog::Cell), &[], &[Grant::Cell { title: b"celltest3 (test)" }], true);
    let b = spawn(code(Prog::NoCell), &[(0, RIGHT_SEND)], false);
    if a.is_none() || b.is_none() {
        crate::kprintln!("[cell3] could not spawn the programs");
        let _ = run_all();
        return;
    }
    // the local-APIC timer is the shell's own tick (pc/main.rs) and keeps running: it preempts the program too
    let ended = run_all();
    let frames1 = frame::used_frames();
    crate::kprintln!(
        "[cell3] {} ended; frames in use {} before and {} after ({}); the longest desk pass in the timer (interrupts open): {} us",
        ended,
        frames0,
        frames1,
        if frames0 == frames1 { "ok" } else { "WRONG" },
        TICK_MAX_US.load(Ordering::Relaxed)
    );
}

/// `vmotest` (suite pc-vmo): run the ring-3 `vmo` program and check that every frame it took came back, that its
/// reservation is gone, and that the one fault is the jump into its not-executable object. Prints pc-perf's two
/// timing lines.
pub fn vmo_test() {
    let (frames0, faults0) = (frame::used_frames(), FAULTS.load(Ordering::Relaxed));
    if spawn(code(Prog::Vmo), &[], false).is_none() {
        crate::kprintln!("[vmo] test: could not spawn the program");
        let _ = run_all();
        return;
    }
    let exited = run_all();
    let (frames1, faults) = (frame::used_frames(), FAULTS.load(Ordering::Relaxed) - faults0);
    let (reserved, b1, b16) = vmo_stats();
    // run_all counts the processes that ended (exit or fault): the one program, stopped by its fault
    let ok = frames1 == frames0 && reserved == 0 && faults == 1 && exited == 1;
    crate::kprintln!(
        "[vmo] test: {} ended, {} fault(s), frames in use {} before and {} after, {} pages still reserved ({})",
        exited, faults, frames0, frames1, reserved, if ok { "ok" } else { "WRONG" }
    );
    crate::kprintln!("[vmo] bench: map 1024 KiB: {} us", b1);
    crate::kprintln!("[vmo] bench: map 16384 KiB: {} us", b16);
}

fn fnv1a_step(mut h: u64, data: &[u8]) -> u64 {
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x100_0000_01B3);
    }
    h
}

#[derive(Clone, Copy)]
struct ParkStats {
    pages: usize,
    raw_pages: usize,
    bytes_in: usize,
    bytes_stored: usize,
    wiped_ok: bool,
}

fn rollback_park_cap(pid: usize, root: u64, va: u64, count: u64, writable: bool) {
    if count == 0 {
        return;
    }
    let mut scratch = alloc::boxed::Box::new([0u8; 4096]);
    for j in 0..count {
        let prev_va = va + j * 4096;
        if let Some(fr) = frame::alloc() {
            if vault_mut()
                .restore(pid as u16, prev_va, &mut scratch, &mut crate::drbg::wipe)
                .is_ok()
            {
                let dst_ptr = crate::mem::virt_of(fr as u64);
                // SAFETY: `fr` is a fresh 4 KiB frame from `frame::alloc()`, 1:1 mapped, not yet in ring 3.
                unsafe { core::ptr::copy_nonoverlapping(scratch.as_ptr(), dst_ptr, 4096) }; // uaccess: kernel 1:1 physical frame restore on park rollback
                crate::drbg::wipe(&mut *scratch);
                if !mmu::map_user_prot_in(root, prev_va, fr as u64, writable, false) {
                    frame::free(fr);
                }
            } else {
                crate::drbg::wipe(&mut *scratch);
                frame::free(fr);
            }
        }
    }
    crate::drbg::wipe(&mut *scratch);
}

fn rollback_wake_cap(pid: usize, root: u64, va: u64, count: u64) {
    for j in 0..count {
        let prev_va = va + j * 4096;
        if let Some(pa) = mmu::unmap_user_in(root, prev_va) {
            let vptr = crate::mem::virt_of(pa);
            // SAFETY: `pa` is a 4 KiB frame unmapped from ring 3 and 1:1 mapped in kernel.
            let page_ref: &[u8; 4096] = unsafe { &*vptr.cast::<[u8; 4096]>() };
            let _ = vault_mut().park(pid as u16, prev_va, page_ref, &mut crate::drbg::wipe);
            // SAFETY: `pa` is still owned by kernel before `frame::free(pa)`, 1:1 mapped.
            let frame_mut: &mut [u8] = unsafe { core::slice::from_raw_parts_mut(vptr, 4096) }; // uaccess: kernel 1:1 physical frame wipe before free
            crate::drbg::wipe(frame_mut);
            frame::free(pa as usize);
        }
    }
}

fn park_vmo_pages_inner(pid: usize, was_on: bool) -> Result<ParkStats, &'static str> {
    let mut total_pages_to_park = 0usize;
    for h in 0..N_CAPS {
        let cap = procs()[pid].caps[h];
        if !cap.valid {
            continue;
        }
        let Kind::Vmo { pages, va, parked } = cap.kind else { continue };
        if va == 0 || parked || (cap.rights & R_WRITE) == 0 {
            continue;
        }
        total_pages_to_park += pages as usize;
    }
    if total_pages_to_park == 0 {
        return Ok(ParkStats { pages: 0, raw_pages: 0, bytes_in: 0, bytes_stored: 0, wiped_ok: true });
    }
    let v = vault_mut();
    if v.max_slots().saturating_sub(v.slots_used()) < total_pages_to_park {
        return Err("vault full");
    }
    let root = procs()[pid].root;
    let mut stats = ParkStats { pages: 0, raw_pages: 0, bytes_in: 0, bytes_stored: 0, wiped_ok: true };
    for h in 0..N_CAPS {
        let cap = procs()[pid].caps[h];
        if !cap.valid {
            continue;
        }
        let Kind::Vmo { pages, va, parked } = cap.kind else { continue };
        if va == 0 || parked || (cap.rights & R_WRITE) == 0 {
            continue;
        }
        let writable = (cap.rights & R_WRITE) != 0;
        for i in 0..pages as u64 {
            let page_va = va + i * 4096;
            let Some(pa) = mmu::unmap_user_in(root, page_va) else {
                rollback_park_cap(pid, root, va, i, writable);
                return Err("unmap failed during park");
            };
            let vptr = crate::mem::virt_of(pa);
            // SAFETY: `pa` is a 4 KiB frame unmapped from ring 3 and 1:1 mapped in kernel.
            let page_ref: &[u8; 4096] = unsafe { &*vptr.cast::<[u8; 4096]>() };
            let out = match vault_mut().park(pid as u16, page_va, page_ref, &mut crate::drbg::wipe) {
                Ok(o) => o,
                Err(_) => {
                    let _ = mmu::map_user_prot_in(root, page_va, pa, writable, false);
                    rollback_park_cap(pid, root, va, i, writable);
                    return Err("vault park failed");
                }
            };
            // SAFETY: `pa` is still owned by kernel before `frame::free(pa)`, 1:1 mapped.
            let frame_mut: &mut [u8] = unsafe { core::slice::from_raw_parts_mut(vptr, 4096) }; // uaccess: kernel 1:1 physical frame wipe before free
            crate::drbg::wipe(frame_mut);
            if frame_mut.iter().any(|&b| b != 0) {
                stats.wiped_ok = false;
            }
            frame::free(pa as usize);
            stats.pages += 1;
            if out.is_raw {
                stats.raw_pages += 1;
            }
            stats.bytes_in += 4096;
            stats.bytes_stored += out.stored_bytes;
            if was_on {
                crate::cpu::sti();
                core::hint::spin_loop();
                crate::cpu::cli();
            }
        }
        procs()[pid].caps[h].kind = Kind::Vmo { pages, va, parked: true };
    }
    Ok(stats)
}

/// ZL-3: compress all writable mapped VMO pages of `pid` into `PageVault`, volatile-wiping each
/// plaintext 4 KiB frame via `drbg::wipe` before `frame::free()`, keeping read-only caps untouched
/// and unconditionally restoring interrupt state on every exit path.
fn park_vmo_pages(pid: usize) -> Result<ParkStats, &'static str> {
    let was_on = crate::cpu::interrupts_on();
    if was_on {
        crate::cpu::cli();
    }
    let res = park_vmo_pages_inner(pid, was_on);
    vault_drop_if_empty();
    if was_on {
        crate::cpu::sti();
    }
    res
}

fn wake_vmo_pages_inner(
    pid: usize,
    was_on: bool,
    scratch_slot: &mut Option<alloc::boxed::Box<[u8; 4096]>>,
) -> Result<(usize, u64), &'static str> {
    let mut total_parked_pages = 0usize;
    for h in 0..N_CAPS {
        let cap = procs()[pid].caps[h];
        if !cap.valid {
            continue;
        }
        let Kind::Vmo { pages, va, parked } = cap.kind else { continue };
        if va == 0 || !parked {
            continue;
        }
        total_parked_pages += pages as usize;
    }
    if total_parked_pages == 0 {
        return Ok((0, 0));
    }
    if frame::total_frames().saturating_sub(frame::used_frames()) < total_parked_pages {
        return Err("oom before wake");
    }
    let root = procs()[pid].root;
    let scratch = scratch_slot.get_or_insert_with(|| alloc::boxed::Box::new([0u8; 4096]));
    let mut restored_pages = 0usize;
    let mut restore_cycles = 0u64;
    for h in 0..N_CAPS {
        let cap = procs()[pid].caps[h];
        if !cap.valid {
            continue;
        }
        let Kind::Vmo { pages, va, parked } = cap.kind else { continue };
        if va == 0 || !parked {
            continue;
        }
        let writable = (cap.rights & R_WRITE) != 0;
        for i in 0..pages as u64 {
            let page_va = va + i * 4096;
            let Some(fr) = frame::alloc() else {
                rollback_wake_cap(pid, root, va, i);
                return Err("oom restoring parked page");
            };
            let t0 = crate::timer::cycles();
            if vault_mut()
                .restore(pid as u16, page_va, &mut **scratch, &mut crate::drbg::wipe)
                .is_err()
            {
                frame::free(fr);
                rollback_wake_cap(pid, root, va, i);
                return Err("vault restore failed");
            }
            restore_cycles = restore_cycles.saturating_add(crate::timer::cycles().saturating_sub(t0));
            let dst_ptr = crate::mem::virt_of(fr as u64);
            // SAFETY: `fr` is a fresh 4 KiB frame from `frame::alloc()`, 1:1 mapped, not yet in ring 3.
            unsafe { core::ptr::copy_nonoverlapping(scratch.as_ptr(), dst_ptr, 4096) }; // uaccess: kernel 1:1 physical frame restore from PageVault
            crate::drbg::wipe(&mut **scratch);
            if !mmu::map_user_prot_in(root, page_va, fr as u64, writable, false) {
                // SAFETY: `fr` holds the restored page bytes and is 1:1 mapped.
                let page_ref: &[u8; 4096] = unsafe { &*dst_ptr.cast::<[u8; 4096]>() };
                let _ = vault_mut().park(pid as u16, page_va, page_ref, &mut crate::drbg::wipe);
                // SAFETY: `fr` is still owned by kernel before `frame::free(fr)`, 1:1 mapped.
                let frame_mut: &mut [u8] = unsafe { core::slice::from_raw_parts_mut(dst_ptr, 4096) }; // uaccess: kernel 1:1 physical frame wipe before free
                crate::drbg::wipe(frame_mut);
                frame::free(fr);
                rollback_wake_cap(pid, root, va, i);
                return Err("map_user_prot_in failed during wake");
            }
            restored_pages += 1;
            if was_on {
                crate::cpu::sti();
                core::hint::spin_loop();
                crate::cpu::cli();
            }
        }
        procs()[pid].caps[h].kind = Kind::Vmo { pages, va, parked: false };
    }
    let avg_us = if restored_pages > 0 {
        ((restore_cycles as u128).saturating_mul(1_000_000) / (crate::timer::hz().max(1) as u128 * restored_pages as u128)) as u64
    } else {
        0
    };
    Ok((restored_pages, avg_us))
}

/// ZL-3: restore all parked VMO pages of `pid` from `PageVault` into fresh frames preserving
/// `R_WRITE` and `W^X`, volatile-wiping vault slots and scratch bytes via `drbg::wipe`, and
/// unconditionally wiping scratch + restoring interrupt state on every exit path.
fn wake_vmo_pages(pid: usize) -> Result<(usize, u64), &'static str> {
    let was_on = crate::cpu::interrupts_on();
    if was_on {
        crate::cpu::cli();
    }
    let mut scratch = None;
    let res = wake_vmo_pages_inner(pid, was_on, &mut scratch);
    if let Some(ref mut buf) = scratch {
        crate::drbg::wipe(&mut **buf);
    }
    vault_drop_if_empty();
    if was_on {
        crate::cpu::sti();
    }
    res
}

fn fill_vmo_pattern(root: u64, va: u64, pages: usize, seed: u64) -> Result<u64, &'static str> {
    let mut hash = 0xCBF2_9CE4_8422_2325u64;
    let sample = b"AfriSovera Zero-Lag ZL-3 structured ring-3 VMO page; frame=ok; cycle=";
    for i in 0..pages {
        let Some(pa) = mmu::user_frame_in(root, va + i as u64 * 4096) else {
            return Err("missing VMO frame");
        };
        // SAFETY: `pa` is a 4 KiB mapped user frame accessed by kernel 1:1 address during test setup.
        let buf: &mut [u8] = unsafe { core::slice::from_raw_parts_mut(crate::mem::virt_of(pa), 4096) }; // uaccess: kernel 1:1 test pattern fill
        if i % 8 == 7 {
            let mut x = seed ^ ((i as u64).wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15));
            if x == 0 {
                x = 0xD1B5_4A32_D192_ED03;
            }
            for chunk in buf.chunks_exact_mut(8) {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                chunk.copy_from_slice(&x.to_le_bytes());
            }
        } else if i % 4 == 0 {
            buf.fill(0);
        } else if i % 4 == 1 {
            let word = [(seed as u8) ^ 0x12, 0x34, 0x56, (i as u8) ^ 0x78];
            for (j, b) in buf.iter_mut().enumerate() {
                *b = word[j % 4];
            }
        } else {
            for (j, b) in buf.iter_mut().enumerate() {
                *b = sample[(j + i * 7) % sample.len()];
            }
            buf[0] = (seed & 0xFF) as u8;
            buf[1] = (i & 0xFF) as u8;
        }
        hash = fnv1a_step(hash, buf);
    }
    Ok(hash)
}

fn cleanup_unstarted_proc(pid: usize) {
    ended(pid);
    let pages = procs()[pid].vmo_pages;
    mmu::free_space(procs()[pid].root);
    VMO_RESERVED.fetch_sub(pages as usize, Ordering::Relaxed);
    procs()[pid] = FREE;
    release_kstack(pid);
}

fn hash_vmo_pages(root: u64, va: u64, pages: usize) -> Result<u64, &'static str> {
    let mut hash = 0xCBF2_9CE4_8422_2325u64;
    for i in 0..pages {
        let Some(pa) = mmu::user_frame_in(root, va + i as u64 * 4096) else {
            return Err("missing VMO frame on verify");
        };
        // SAFETY: `pa` is a 4 KiB mapped user frame accessed by kernel 1:1 address during test verify.
        let buf: &[u8] = unsafe { core::slice::from_raw_parts(crate::mem::virt_of(pa), 4096) }; // uaccess: kernel 1:1 test pattern verify
        hash = fnv1a_step(hash, buf);
    }
    Ok(hash)
}

/// `zerolagtest` (suite `pc-zerolag`, test rig only): verifies ZL-1 frame reserve + 70% UI CPU floor
/// (and work-conserving fallback), ZL-3 PageVault 64-page compression/restore/wipe, and ZL-4 20-cycle
/// zero-leak audit across frames, heap, VMOs, vault slots, and afrifs V3 blocks.
pub fn zerolag_test(_args: &str) {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        crate::kprintln!("[zerolag] refused: requires fw_cfg opt/afrisovera/test-grants");
        return;
    }

    // 1. ZL-1 Frame Reserve enforcement
    let total = frame::total_frames();
    let used0 = frame::used_frames();
    let reserve = frame::ui_reserve_frames();
    let expected_res = if total >= 2048 { (total / 8).clamp(256, 1024) } else { total / 8 };
    let mut reserve_ok = reserve == expected_res && total > used0 + reserve;
    if let Some(tmp_root) = mmu::new_space() {
        let mut idx = 0u64;
        while let Some(fr) = frame::alloc_for_workload() {
            let va = mmu::USER_BASE + 0x1_0000_0000 + idx * 4096;
            if !mmu::map_user_in(tmp_root, va, fr as u64, true) {
                frame::free(fr);
                reserve_ok = false;
                break;
            }
            idx += 1;
        }
        let rem_at_stop = frame::total_frames().saturating_sub(frame::used_frames());
        let bg_refused = frame::alloc_for_workload().is_none();
        let ui_fr = frame::alloc();
        let ui_ok = ui_fr.is_some();
        if let Some(f) = ui_fr {
            frame::free(f);
        }
        let vmo_refused = if let Some(tp) = spawn(code(Prog::Sleep), &[], false) {
            let h = vmo_create(tp, 4 * 4096);
            let r = vmo_map(tp, h, 0, 4 * 4096, PROT_READ | PROT_WRITE);
            cleanup_unstarted_proc(tp);
            r == err(E_NOMEM)
        } else {
            false
        };
        mmu::free_space(tmp_root);
        let used_after_res = frame::used_frames();
        reserve_ok &= rem_at_stop <= reserve && bg_refused && ui_ok && vmo_refused && used_after_res == used0;
        crate::kprintln!(
            "[zerolag] zl1-reserve: total={} reserve={} rem={} bg_refused={} vmo_refused={} ui_ok={} frames={}/{} ({})",
            total, reserve, rem_at_stop, bg_refused, vmo_refused, ui_ok, used0, used_after_res,
            if reserve_ok { "ok" } else { "WRONG" }
        );
    } else {
        crate::kprintln!("[zerolag] zl1-reserve: new_space failed (WRONG)");
    }

    // 2. ZL-1 70% foreground / <= 30% background CPU floor + work-conserving fallback
    let fg = spawn(code(Prog::ZlSpin), &[], true);
    let bg = spawn(code(Prog::ZlSpin), &[], true);
    let mut cpu_ok = false;
    if let (Some(fs), Some(bs)) = (fg, bg) {
        procs()[fs].frame.rdi = 28;
        procs()[fs].bg_workload = false;
        procs()[bs].frame.rdi = 25;
        procs()[bs].bg_workload = true;
        // SAFETY: single core, before run_all.
        unsafe {
            ZL_TRACK_BG_SLOT = Some(bs);
            ZL_FG_SNAP = (0, 0);
        }
        let ended_cnt = run_all();
        // SAFETY: single core, after run_all.
        let (fg_sl, bg_during) = unsafe {
            ZL_TRACK_BG_SLOT = None;
            ZL_FG_SNAP
        };
        let sum = fg_sl + bg_during;
        let pct_fg = if sum > 0 { fg_sl * 100 / sum } else { 0 };
        cpu_ok = ended_cnt == 2 && fg_sl >= 28 && sum > 0 && fg_sl * 10 >= sum * 7;
        crate::kprintln!(
            "[zerolag] zl1-cpu: fg={} bg_during={} fg_pct={}% ended={} ({})",
            fg_sl, bg_during, pct_fg, ended_cnt, if cpu_ok { "ok" } else { "WRONG" }
        );
    } else {
        let _ = run_all();
        crate::kprintln!("[zerolag] zl1-cpu: spawn failed (WRONG)");
    }

    let fg_blk = spawn(code(Prog::ZlRecv), &[(0, RIGHT_RECV)], true);
    let bg_wake = spawn(code(Prog::ZlSend), &[(0, RIGHT_SEND)], true);
    let mut wc_ok = false;
    if let (Some(fs), Some(bs)) = (fg_blk, bg_wake) {
        procs()[fs].bg_workload = false;
        procs()[bs].bg_workload = true;
        let ended_cnt = run_all();
        wc_ok = ended_cnt == 2;
        crate::kprintln!(
            "[zerolag] zl1-workconserving: ended={} ({})",
            ended_cnt, if wc_ok { "ok" } else { "WRONG" }
        );
    } else {
        let _ = run_all();
        crate::kprintln!("[zerolag] zl1-workconserving: spawn failed (WRONG)");
    }

    // 3. ZL-3 PageVault 256-page park/restore/wipe test (including 1/8 PRNG Payload::Raw, RO bundle guard, VaultFull rollback, and CELL_PID hook)
    let f3_0 = frame::used_frames();
    let h3_0 = crate::heap::held();
    let mut zl3_ok = false;
    if let Some(p3) = spawn_with(code(Prog::ZlVmo), &[], &[Grant::Bundle { bytes: b"AfriSovera RO Bundle Guard" }], true) {
        let h = vmo_create(p3, 256 * 4096);
        let at = vmo_map(p3, h, 0, 256 * 4096, PROT_READ | PROT_WRITE);
        if at >= MAP_LO {
            let root = procs()[p3].root;
            let ro_before = mmu::user_mapped_in(root, MAP_LO) && !mmu::user_writable_in(root, MAP_LO);
            let ro_hash0 = hash_vmo_pages(root, MAP_LO, 1).unwrap_or(0);
            if let Ok(h_orig) = fill_vmo_pattern(root, at, 256, 0xA5) {
                let f_mapped = frame::used_frames();
                if let Ok(stats) = park_vmo_pages(p3) {
                    let f_parked = frame::used_frames();
                    let ro_during = mmu::user_mapped_in(root, MAP_LO) && !mmu::user_writable_in(root, MAP_LO);
                    let ratio_x10 = if stats.bytes_stored > 0 { stats.bytes_in * 10 / stats.bytes_stored } else { 0 };
                    let parked_ok = stats.pages == 256
                        && stats.raw_pages == 32
                        && vault_slots_used() == 256
                        && f_mapped.saturating_sub(f_parked) == 256
                        && stats.wiped_ok
                        && ratio_x10 >= 25;

                    let vaultfull_ok = if let Some(pf) = spawn(code(Prog::ZlVmo), &[], true) {
                        let fh = vmo_create(pf, 769 * 4096);
                        let fat = vmo_map(pf, fh, 0, 769 * 4096, PROT_READ | PROT_WRITE);
                        let ok = if fat == MAP_LO {
                            let pf_root = procs()[pf].root;
                            if let Ok(h_pf0) = fill_vmo_pattern(pf_root, fat, 769, 0x5A) {
                                let irq_before = crate::cpu::interrupts_on();
                                let f_vf0 = frame::used_frames();
                                let vf_err = park_vmo_pages(pf).is_err();
                                let irq_after = crate::cpu::interrupts_on();
                                let f_vf1 = frame::used_frames();
                                let h_pf1 = hash_vmo_pages(pf_root, fat, 769).unwrap_or(0);
                                vf_err
                                    && irq_before
                                    && irq_after
                                    && f_vf0 == f_vf1
                                    && h_pf1 == h_pf0
                                    && vault_slots_used() == 256
                            } else {
                                false
                            }
                        } else {
                            false
                        };
                        cleanup_unstarted_proc(pf);
                        ok && frame::used_frames() == f_parked && vault_slots_used() == 256
                    } else {
                        false
                    };

                    if let Ok((rp, avg_us)) = wake_vmo_pages(p3) {
                        let ro_after = mmu::user_mapped_in(root, MAP_LO)
                            && !mmu::user_writable_in(root, MAP_LO)
                            && hash_vmo_pages(root, MAP_LO, 1).unwrap_or(0) == ro_hash0;
                        let ro_preserved = ro_before && ro_during && ro_after;
                        let h_wake = hash_vmo_pages(root, at, 256).unwrap_or(0);
                        let _ = run_all();
                        let f3_1 = frame::used_frames();
                        let h3_1 = crate::heap::held();
                        let restore_budget_us = if cfg!(debug_assertions) { 250 } else { 50 };
                        zl3_ok = parked_ok
                            && vaultfull_ok
                            && ro_preserved
                            && rp == 256
                            && avg_us < restore_budget_us
                            && h_wake == h_orig
                            && vault_slots_used() == 0
                            && vmo_reserved_pages() == 0
                            && f3_1 == f3_0
                            && h3_1 == h3_0;
                        crate::kprintln!(
                            "[zerolag] zl3-vault: pages={} raw={} in={}B stored={}B ratio={}.{}x avg_restore={}us wiped={} exact={} ro_preserved={} vaultfull_rollback={} slots={} frames={}/{} heap={}/{} ({})",
                            stats.pages, stats.raw_pages, stats.bytes_in, stats.bytes_stored, ratio_x10 / 10, ratio_x10 % 10,
                            avg_us, stats.wiped_ok, h_wake == h_orig, ro_preserved,
                            if vaultfull_ok { "ok" } else { "WRONG" },
                            vault_slots_used(), f3_0, f3_1, h3_0, h3_1, if zl3_ok { "ok" } else { "WRONG" }
                        );
                    } else {
                        let _ = run_all();
                    }
                } else {
                    let _ = run_all();
                }
            } else {
                let _ = run_all();
            }
        } else {
            let _ = run_all();
        }
    } else {
        let _ = run_all();
    }
    if !zl3_ok {
        crate::kprintln!("[zerolag] zl3-vault: FAILED");
    }

    let fc_0 = frame::used_frames();
    let hc_0 = crate::heap::held();
    let mut zl3_cell_ok = false;
    if let Some(pc_cell) = spawn(code(Prog::ZlVmo), &[], true) {
        let ch = vmo_create(pc_cell, 16 * 4096);
        let c_at = vmo_map(pc_cell, ch, 0, 16 * 4096, PROT_READ | PROT_WRITE);
        if c_at == MAP_LO {
            let c_root = procs()[pc_cell].root;
            if let Ok(h_c0) = fill_vmo_pattern(c_root, c_at, 16, 0xC3) {
                let fc_mapped = frame::used_frames();
                // SAFETY: single core, shell test harness context.
                let prev_cell = unsafe { CELL_PID };
                // SAFETY: single core, shell test harness context.
                unsafe { CELL_PID = Some(pc_cell) };
                cell_vault_park();
                let fc_parked = frame::used_frames();
                let slots_parked = vault_slots_used();
                let frames_reclaimed = fc_mapped.saturating_sub(fc_parked);
                let wake_ok = cell_vault_wake();
                // SAFETY: single core, shell test harness context.
                unsafe { CELL_PID = prev_cell };
                let h_c1 = hash_vmo_pages(c_root, c_at, 16).unwrap_or(0);
                let _ = run_all();
                let fc_1 = frame::used_frames();
                let hc_1 = crate::heap::held();
                zl3_cell_ok = slots_parked == 16
                    && frames_reclaimed == 16
                    && wake_ok
                    && h_c1 == h_c0
                    && vault_slots_used() == 0
                    && vmo_reserved_pages() == 0
                    && fc_1 == fc_0
                    && hc_1 == hc_0;
                crate::kprintln!(
                    "[zerolag] zl3-cell-vault: pages=16 slots_parked={} frames_reclaimed={} wake={} slots={} frames={}/{} heap={}/{} ({})",
                    slots_parked, frames_reclaimed, if wake_ok { "ok" } else { "WRONG" },
                    vault_slots_used(), fc_0, fc_1, hc_0, hc_1, if zl3_cell_ok { "ok" } else { "WRONG" }
                );
            } else {
                let _ = run_all();
            }
        } else {
            let _ = run_all();
        }
    } else {
        let _ = run_all();
    }
    if !zl3_cell_ok {
        crate::kprintln!("[zerolag] zl3-cell-vault: FAILED");
    }

    // 4. ZL-4 20-cycle zero-leak audit across spawn, VMO, PageVault, afrifs V3, and IRQ tick gap
    let mut file_buf = [0u8; 4096];
    let fsample = b"ZL-4 afrifs V3 zero-rot CoW persistence and reclaim check; ";
    for (i, b) in file_buf.iter_mut().enumerate() {
        *b = fsample[i % fsample.len()];
    }
    if crate::vfs::v1_mounted() {
        let _ = crate::vfs::scope_write_at(crate::vfs::ScopeKind::Drive, "zl/zerolag_cycle.bin", 0, &file_buf);
        let _ = crate::vfs::scope_delete(crate::vfs::ScopeKind::Drive, "zl/zerolag_cycle.bin");
    }
    let f4_0 = frame::used_frames();
    let h4_0 = crate::heap::held();
    let vmo4_0 = vmo_reserved_pages();
    let vault4_0 = vault_slots_used();
    let vfs4_0 = crate::vfs::v1_free_blocks();
    crate::cpu::tick_gap_reset();

    let mut cycles_ok = 0u32;
    for cycle in 0..20u64 {
        let Some(pc) = spawn(code(Prog::ZlVmo), &[], true) else { break };
        let vh = vmo_create(pc, 4 * 4096);
        let vat = vmo_map(pc, vh, 0, 4 * 4096, PROT_READ | PROT_WRITE);
        if vat != MAP_LO {
            let _ = run_all();
            break;
        }
        let root = procs()[pc].root;
        let Ok(h0) = fill_vmo_pattern(root, vat, 4, cycle + 1) else {
            let _ = run_all();
            break;
        };
        let Ok(st4) = park_vmo_pages(pc) else {
            let _ = run_all();
            break;
        };
        if st4.pages != 4 || !st4.wiped_ok {
            let _ = run_all();
            break;
        }
        let Ok((4, _)) = wake_vmo_pages(pc) else {
            let _ = run_all();
            break;
        };
        if hash_vmo_pages(root, vat, 4).unwrap_or(0) != h0 {
            let _ = run_all();
            break;
        }
        if run_all() != 1 {
            break;
        }
        if crate::vfs::v1_mounted() {
            file_buf[0] = (cycle & 0xFF) as u8;
            if crate::vfs::scope_write_at(crate::vfs::ScopeKind::Drive, "zl/zerolag_cycle.bin", 0, &file_buf).is_err() {
                crate::kprintln!("[zerolag] zl4 vfs write cycle {} err", cycle);
                break;
            }
            if crate::vfs::scope_delete(crate::vfs::ScopeKind::Drive, "zl/zerolag_cycle.bin").is_err() {
                crate::kprintln!("[zerolag] zl4 vfs delete cycle {} err", cycle);
                break;
            }
        }
        cycles_ok += 1;
    }

    let gap_us = crate::cpu::tick_gap_max_us();
    let f4_1 = frame::used_frames();
    let h4_1 = crate::heap::held();
    let vmo4_1 = vmo_reserved_pages();
    let vault4_1 = vault_slots_used();
    let vfs4_1 = crate::vfs::v1_free_blocks();
    let (vfs_ok, vfs_exp, vfs_got) = match (vfs4_0, vfs4_1) {
        (Some((fb0, tl0)), Some((fb1, tl1))) => {
            let exp = fb0.saturating_sub(tl1.saturating_sub(tl0));
            (fb1 == exp && exp > 0, exp, fb1)
        }
        _ => (false, 0, 0),
    };
    let zl4_ok = cycles_ok == 20
        && f4_1 == f4_0
        && h4_1 == h4_0
        && vmo4_0 == 0
        && vmo4_1 == 0
        && vault4_0 == 0
        && vault4_1 == 0
        && vfs_ok
        && gap_us <= 20_000;
    crate::kprintln!(
        "[zerolag] zl4-audit: cycles={}/20 frames={}/{} heap={}/{} vmo={} vault={} vfs_free={}/{} tick_gap={}us ({})",
        cycles_ok, f4_0, f4_1, h4_0, h4_1, vmo4_1, vault4_1, vfs_exp, vfs_got, gap_us,
        if zl4_ok { "ok" } else { "WRONG" }
    );
    let all_ok = reserve_ok && cpu_ok && wc_ok && zl3_ok && zl3_cell_ok && zl4_ok;
    crate::kprintln!("[zerolag] summary: {}", if all_ok { "PASS" } else { "FAIL" });
}

/// The kernel memory the `uptr` program aims at (suite pc-userptr, gap G2 on the PC). Every call it makes must be
/// refused, so these bytes stay as they are and are never spoken.
static mut UPTR_CANARY: [u8; 16] = *b"G2-CANARY-INTACT";

/// `smapprobe` (suite pc-userptr, the test rig only): the kernel reads a ring-3 page plainly, outside pc/uaccess.rs.
/// With SMAP on, the #PF handler names it and halts (that line is the proof SMAP is working); without SMAP the read
/// goes through and is reported, and the program (the `fault` one) then runs and ends by its own fault.
pub fn smap_probe() {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        crate::kprintln!("[smap] refused: only the test rig (fw_cfg opt/afrisovera/test-grants) may run the probe");
        return;
    }
    let Some(slot) = spawn(code(Prog::Fault), &[], false) else {
        crate::kprintln!("[smap] probe: could not spawn a program");
        return;
    };
    let back = mmu::cr3();
    crate::kprintln!(
        "[smap] probe: a plain kernel read of P{}'s code page at {:#x}, SMAP {}",
        slot,
        CODE_VA,
        if crate::uaccess::smap_on() { "on" } else { "not in this CPU" }
    );
    mmu::switch_to(procs()[slot].root);
    // SAFETY: deliberate: the page is mapped (present, USER) in the space just made current; with SMAP on this read
    // faults, which is the point of the probe. // uaccess: the SMAP probe itself
    let v = unsafe { core::ptr::read_volatile(CODE_VA as *const u8) }; // uaccess: the SMAP probe itself // c2: a ring-3 address, read on purpose (the SMAP and AC tests)
    mmu::switch_to(back);
    crate::kprintln!("[smap] probe read {:#x} from ring-3 memory: nothing stopped it", v);
    let _ = run_all();
}

/// `actest` (suite pc-userptr, the test rig only): the ring-3 `acset` program sets RFLAGS.AC itself, then asks for
/// SYS_TEST_RAWREAD. With the AC clear at every kernel entry, SMAP stops the read (named by the #PF handler, halted);
/// without it the read goes through and the program prints the byte.
pub fn ac_test() {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        crate::kprintln!("[actest] refused: only the test rig (fw_cfg opt/afrisovera/test-grants) may run it");
        return;
    }
    let Some(slot) = spawn(code(Prog::AcSet), &[], false) else {
        crate::kprintln!("[actest] could not spawn the program");
        return;
    };
    crate::kprintln!("[actest] P{} sets RFLAGS.AC, then asks for a raw kernel read of its code page, SMAP {}", slot,
        if crate::uaccess::smap_on() { "on" } else { "not in this CPU" });
    let _ = run_all();
    crate::kprintln!("[actest] the raw read went through: nothing stopped it");
}

/// `uptrtest` (suite pc-userptr, the test rig only): run the ring-3 `uptr` program with the canary's kernel address
/// in rdi and a CELL handle (so CELL_PUT reaches its pointer check), then check the canary, that the program ended
/// without a fault, and that every frame came back.
pub fn uptr_test() {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        crate::kprintln!("[uptr] refused: only the test rig (fw_cfg opt/afrisovera/test-grants) may grant a cell window");
        return;
    }
    if !crate::desk::shown() {
        crate::kprintln!("[uptr] the desk is not showing (open it with: desk)");
        return;
    }
    let canary = core::ptr::addr_of_mut!(UPTR_CANARY);
    // SAFETY: single core, shell context; nothing else touches the canary.
    unsafe { canary.write_volatile(*b"G2-CANARY-INTACT") }; // uaccess: the kernel's own canary
    let (frames0, faults0) = (frame::used_frames(), FAULTS.load(Ordering::Relaxed));
    let Some(slot) = spawn_with(
        code(Prog::Uptr),
        &[],
        &[
            Grant::Cell { title: b"uptrtest (test)" },
            Grant::Net { classes: 1, listen_ports: [80, 0, 0, 0], udp_port: 53 },
            Grant::Random,
            Grant::Time,
            Grant::VfsScope { scope: crate::vfs::ScopeKind::Www },
            Grant::LanDhcpRa,
            Grant::VfsScope { scope: crate::vfs::ScopeKind::AcmeWrite },
            Grant::GateSpawn,
        ],
        false,
    ) else {
        crate::kprintln!("[uptr] test: could not spawn the program");
        let _ = run_all();
        return;
    };
    procs()[slot].frame.rdi = canary as u64;
    crate::kprintln!("[uptr] P{} aims at the kernel canary at {:#x}", slot, canary as u64);
    let exited = run_all();
    // SAFETY: as above; read through the pointer so the check sees memory, not a cached constant.
    let c = unsafe { canary.read_volatile() }; // uaccess: the kernel's own canary
    if &c == b"G2-CANARY-INTACT" {
        crate::kprintln!("[uptr] G2-CANARY intact");
    } else {
        crate::kprintln!("[uptr] G2-CANARY OVERWRITTEN by a ring-3 pointer: \"{}\"", core::str::from_utf8(&c).unwrap_or("?"));
    }
    let (frames1, faults) = (frame::used_frames(), FAULTS.load(Ordering::Relaxed) - faults0);
    let ok = frames1 == frames0 && faults == 0 && exited == 1;
    crate::kprintln!(
        "[uptr] test: {} ended, {} fault(s), frames in use {} before and {} after ({})",
        exited, faults, frames0, frames1, if ok { "ok" } else { "WRONG" }
    );
}

/// Test-rig command (`fw_cfg opt/afrisovera/test-grants` only): seed `/srv/www`, `/srv/acme-challenge`,
/// and `/etc/afrihost/zones` (or SC-8b TLS/drive/fill75 fixtures) on the mounted `afrifs` volume.
pub fn afrihost_seed(arg: &str) {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        crate::kprintln!("[afrihost] seed refused: requires fw_cfg opt/afrisovera/test-grants");
        return;
    }
    match arg {
        "sc8b" => {
            if crate::vfs::afrihost_seed_sc8b_v1() {
                crate::kprintln!("[afrihost] seeded sc8b v1");
            } else {
                crate::kprintln!("[afrihost] seed sc8b skipped (no mounted v1 disk or fw_cfg)");
            }
        }
        "fill75" => {
            if crate::vfs::afrihost_seed_fill75_v1() {
                crate::kprintln!("[afrihost] seeded fill75 v1");
            } else {
                crate::kprintln!("[afrihost] seed fill75 skipped (no mounted v1 disk)");
            }
        }
        "l2c" => {
            if crate::vfs::afrihost_seed_l2c_v1() {
                crate::kprintln!("[afrihost] seeded l2c v1");
            } else {
                crate::kprintln!("[afrihost] seed l2c skipped (no mounted v1 disk or fw_cfg)");
            }
        }
        _ => {
            if crate::vfs::afrihost_seed_test_v1() {
                crate::kprintln!("[afrihost] seeded v1");
            } else {
                crate::kprintln!("[afrihost] seed skipped (no mounted v1 disk)");
            }
        }
    }
}

/// Test-rig command (`fw_cfg opt/afrisovera/test-grants` only): run ring-3 `afri-httpd` (:80),
/// `afri-dns` (udp:53), and `Prog::S3Multi` (`Grant::NetMulti`, 4 simultaneous outbound S3 TCP
/// sockets) concurrently over the Single-Pass `NET_RX_USED` RX demuxer.
pub fn afrinet_concurrent_host_test(args: &str) {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        crate::kprintln!("[afrinet] hosttest refused: requires fw_cfg opt/afrisovera/test-grants");
        return;
    }
    let mut w = args.split_whitespace();
    let (Some(ip_s), Some(port_s)) = (w.next(), w.next()) else {
        crate::kprintln!("usage: afrinet hosttest <peer_ip> <peer_port>");
        return;
    };
    let mut octs = [0u8; 4];
    let mut parts = ip_s.split('.');
    let mut valid_ip = true;
    for slot in &mut octs {
        match parts.next().and_then(|p| p.parse::<u8>().ok()) {
            Some(v) => *slot = v,
            None => {
                valid_ip = false;
                break;
            }
        }
    }
    if !valid_ip || parts.next().is_some() {
        crate::kprintln!("[afrinet] hosttest: bad peer IP");
        return;
    }
    let Ok(peer_port) = port_s.parse::<u16>() else {
        crate::kprintln!("[afrinet] hosttest: bad peer port");
        return;
    };
    // SAFETY: single-core shell context before spawning daemons.
    unsafe { SRV_STOP = false };
    let frames0 = frame::used_frames();
    let http_grants = [
        Grant::Net { classes: 0, listen_ports: [80, 0, 0, 0], udp_port: 0 },
        Grant::VfsScope { scope: crate::vfs::ScopeKind::Www },
        Grant::VfsScope { scope: crate::vfs::ScopeKind::AcmeChallenge },
        Grant::VfsScope { scope: crate::vfs::ScopeKind::Www },
        Grant::VfsScope { scope: crate::vfs::ScopeKind::Drive },
    ];
    let dns_grants = [
        Grant::Net { classes: 0, listen_ports: [0, 0, 0, 0], udp_port: 53 },
        Grant::VfsScope { scope: crate::vfs::ScopeKind::Zones },
    ];
    let multi_grants = [Grant::NetMulti {
        classes: 0b0111,
        listen_ports: [0, 0, 0, 0],
        udp_port: 0,
        egress: crate::afriwall::EgressPolicy::FullWan,
    }];
    let h = spawn_with(code(Prog::AfriHttpd), &[], &http_grants, true);
    let d = spawn_with(code(Prog::AfriDns), &[], &dns_grants, true);
    let m = spawn_with(code(Prog::S3Multi), &[], &multi_grants, true);
    if let Some(mslot) = m {
        procs()[mslot].frame.rdi = u32::from_be_bytes(octs) as u64;
        procs()[mslot].frame.rsi = peer_port as u64;
    }
    if h.is_none() || d.is_none() || m.is_none() {
        crate::kprintln!("[afrinet] hosttest: could not spawn processes");
        let _ = run_all();
        return;
    }
    crate::cpu::tick_gap_reset();
    let ended = run_all();
    let gap_us = crate::cpu::tick_gap_max_us();
    let (l, c, u) = crate::virtio::srv_stats();
    let s3_open = crate::virtio::s3_open_count();
    let (avail, used, recycled) = crate::virtio::net_rx_ring_snapshot();
    let ring_ok = crate::virtio::net_rx_ring_ok();
    let frames1 = frame::used_frames();
    let ok = ended == 3 && frames0 == frames1 && l == 0 && c == 0 && u == 0 && s3_open == 0 && ring_ok;
    crate::kprintln!(
        "[afrinet] hosttest: {} ended; open {}/{}/{}; s3_open {}; ring_ok={} avail={} used={} rec={}; frames {}->{} ({})",
        ended, l, c, u, s3_open, ring_ok, avail, used, recycled, frames0, frames1, if ok { "ok" } else { "WRONG" }
    );
    crate::kprintln!("[afrihost] max tick gap: {} us", gap_us);
}

static AFRIHOST_ACTIVE: AtomicBool = AtomicBool::new(false);
static AFRISYNC_ACTIVE: AtomicBool = AtomicBool::new(false);
static AFRI_AI_ACTIVE: AtomicBool = AtomicBool::new(false);
static AFRI_AI_JOBS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// True while ring-3 `afri-httpd` and `afri-dns` (`afrihost`) are active.
#[allow(dead_code)]
pub fn afrihost_active() -> bool {
    AFRIHOST_ACTIVE.load(Ordering::Relaxed)
}

/// True while ring-3 `afri-sync` is active.
#[allow(dead_code)]
pub fn afrisync_active() -> bool {
    AFRISYNC_ACTIVE.load(Ordering::Relaxed)
}

/// True while ring-3 `afri-ai-cluster` background worker is active.
#[allow(dead_code)]
pub fn afriai_worker_active() -> bool {
    AFRI_AI_ACTIVE.load(Ordering::Relaxed)
}

/// Total completed cluster AI jobs recorded by the kernel runtime.
#[allow(dead_code)]
pub fn afriai_completed_jobs() -> u32 {
    AFRI_AI_JOBS.load(Ordering::Relaxed)
}

fn webmail_http_net_grant() -> Grant<'static> {
    Grant::NetMulti {
        classes: 0b01000,
        listen_ports: [80, 443, 0, 0],
        udp_port: 0,
        egress: crate::afriwall::EgressPolicy::allowlist(&[
            crate::afriwall::CidrRule::new([127, 0, 0, 1], 32, 465, 465, crate::afriwall::PROTO_MASK_TCP),
            crate::afriwall::CidrRule::new([127, 0, 0, 1], 32, 993, 993, crate::afriwall::PROTO_MASK_TCP),
        ]),
    }
}

/// Start ring-3 `afri-httpd` (:80/:443) and `afri-dns` (udp:53). When `arg == "webmail"`, grants
/// least-privilege loopback-only `Grant::NetMulti` (`classes = 0b01000`, `127.0.0.1:{465,993}`).
pub fn afrihost_run(arg: &str) {
    // SAFETY: single-core shell context before spawning daemons.
    unsafe { SRV_STOP = false };
    let webmail = arg.trim() == "webmail";
    let frames0 = frame::used_frames();
    let http_net = if webmail {
        webmail_http_net_grant()
    } else {
        Grant::Net { classes: 0, listen_ports: [80, 443, 0, 0], udp_port: 0 }
    };
    let http_grants = [
        http_net,
        Grant::VfsScope { scope: crate::vfs::ScopeKind::Www },
        Grant::VfsScope { scope: crate::vfs::ScopeKind::AcmeChallenge },
        Grant::VfsScope { scope: crate::vfs::ScopeKind::TlsKeys },
        Grant::VfsScope { scope: crate::vfs::ScopeKind::Drive },
        Grant::Random,
        Grant::Time,
        Grant::GateSpawn,
    ];
    let dns_grants = [
        Grant::Net { classes: 0, listen_ports: [0, 0, 0, 0], udp_port: 53 },
        Grant::VfsScope { scope: crate::vfs::ScopeKind::Zones },
    ];
    let h = spawn_with(code(Prog::AfriHttpd), &[], &http_grants, true);
    let d = spawn_with(code(Prog::AfriDns), &[], &dns_grants, true);
    if h.is_none() || d.is_none() {
        crate::kprintln!("[afrihost] could not spawn daemons");
        let _ = run_all();
        return;
    }
    AFRIHOST_ACTIVE.store(true, Ordering::Release);
    crate::cpu::tick_gap_reset();
    let ended = run_all();
    AFRIHOST_ACTIVE.store(false, Ordering::Release);
    let gap_us = crate::cpu::tick_gap_max_us();
    let (l, c, u) = crate::virtio::srv_stats();
    let s3_open = crate::virtio::s3_open_count();
    let frames1 = frame::used_frames();
    let ok = frames0 == frames1 && l == 0 && c == 0 && u == 0 && (!webmail || s3_open == 0);
    crate::kprintln!(
        "[afrihost] {} ended; sockets open {}/{}/{}; frames in use {} before and {} after ({})",
        ended, l, c, u, frames0, frames1, if ok { "ok" } else { "WRONG" }
    );
    crate::kprintln!("[afrihost] max tick gap: {} us", gap_us);
}

/// Test-rig command (`fw_cfg opt/afrisovera/test-grants` only): seed `/etc/afrihost/mail`
/// and `/srv/mail` (or `fill75` for 25% free-space floor testing) on `v1()`.
pub fn afrimail_seed(arg: &str) {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        crate::kprintln!("[afrimail] seed refused: requires fw_cfg opt/afrisovera/test-grants");
        return;
    }
    match arg {
        "fill75" => {
            if crate::vfs::afrimail_seed_fill75_v1() {
                crate::kprintln!("[afrimail] seeded fill75 v1");
            } else {
                crate::kprintln!("[afrimail] seed fill75 skipped (no mounted v1 disk)");
            }
        }
        _ => {
            if crate::vfs::afrimail_seed_v1() {
                crate::kprintln!("[afrimail] seeded mail v1");
            } else {
                crate::kprintln!("[afrimail] seed skipped (no mounted v1 disk or fw_cfg)");
            }
        }
    }
}

fn afrimail_adduser(args: &str) {
    let mut parts = args.split_whitespace();
    let (Some(user), Some(pass), None) = (parts.next(), parts.next(), parts.next()) else {
        crate::kprintln!("afrimail: usage: afrimail adduser <user@domain> <password>");
        return;
    };
    if user.is_empty()
        || pass.is_empty()
        || user.len() > 128
        || pass.len() > 128
        || !user.contains('@')
        || user.contains(':')
        || user.bytes().any(|b| b < 0x21 || b >= 0x7F)
        || pass.bytes().any(|b| b == b'\r' || b == b'\n')
    {
        crate::kprintln!("[afrimail] invalid user or password format");
        return;
    }
    let mut salt = [0u8; 16];
    if crate::rng::fill_secret(&mut salt).is_err() {
        crate::drbg::wipe(&mut salt);
        crate::kprintln!("[afrimail] adduser failed: DRBG unavailable");
        return;
    }
    let mut acc = crate::drbg::hmac_parts(&salt, &[pass.as_bytes()]);
    for i in 1..256u32 {
        acc = crate::drbg::hmac_parts(&acc, &[&salt, &i.to_le_bytes()]);
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut line_buf = [0u8; 256];
    let mut pos = 0usize;
    let ub = user.as_bytes();
    line_buf[pos..pos + ub.len()].copy_from_slice(ub);
    pos += ub.len();
    line_buf[pos] = b':';
    pos += 1;
    for &b in &salt {
        line_buf[pos] = HEX[(b >> 4) as usize];
        line_buf[pos + 1] = HEX[(b & 0xF) as usize];
        pos += 2;
    }
    line_buf[pos] = b':';
    pos += 1;
    for &b in &acc {
        line_buf[pos] = HEX[(b >> 4) as usize];
        line_buf[pos + 1] = HEX[(b & 0xF) as usize];
        pos += 2;
    }
    line_buf[pos] = b'\n';
    pos += 1;

    let res = match core::str::from_utf8(&line_buf[..pos]) {
        Ok(s) => crate::vfs::afrimail_add_user_entry(s),
        Err(_) => Err(crate::vfs::ScopeErr::Inval),
    };
    crate::drbg::wipe(&mut salt);
    crate::drbg::wipe(&mut acc);
    crate::drbg::wipe(&mut line_buf);
    match res {
        Ok(()) => crate::kprintln!("[afrimail] added user {}", user),
        Err(e) => crate::kprintln!("[afrimail] adduser failed: {:?}", e),
    }
}

/// Start ring-3 `userland/afri-mail` (`serve`, `serve relay`, `host`, `adduser`, `zone`, `selftest`, `status`).
pub fn afrimail_run(arg: &str) {
    let trimmed = arg.trim();
    if trimmed == "status" {
        crate::kprintln!(
            "[afrimail] status: ports 25/465/993; max_listeners={}; active={}",
            crate::virtio::SRV_MAX_LISTENERS,
            AFRIHOST_ACTIVE.load(Ordering::Relaxed)
        );
        return;
    }
    if let Some(rest) = trimmed.strip_prefix("adduser") {
        afrimail_adduser(rest.trim());
        return;
    }
    if trimmed == "seed" {
        afrimail_seed("");
        return;
    }

    let (mode, relay, with_host) = match trimmed {
        "" | "serve" => (1u64, false, false),
        "serve relay" | "relay" => (2u64, true, false),
        "host" => (1u64, false, true),
        "host relay" => (2u64, true, true),
        "zone" | "zone sovereign" => (3u64, false, false),
        "zone split" => (4u64, false, false),
        "selftest" => (5u64, false, false),
        _ => {
            crate::kprintln!(
                "afrimail: usage: afrimail serve [relay]|host [relay]|adduser <u@d> <pw>|zone [sovereign|split]|selftest|status"
            );
            return;
        }
    };

    // SAFETY: single-core shell context before spawning daemons.
    unsafe { SRV_STOP = false };
    let frames0 = frame::used_frames();
    let mut want_end = 1u64;

    if with_host {
        let http_grants = [
            webmail_http_net_grant(),
            Grant::VfsScope { scope: crate::vfs::ScopeKind::Www },
            Grant::VfsScope { scope: crate::vfs::ScopeKind::AcmeChallenge },
            Grant::VfsScope { scope: crate::vfs::ScopeKind::TlsKeys },
            Grant::VfsScope { scope: crate::vfs::ScopeKind::Drive },
            Grant::Random,
            Grant::Time,
            Grant::GateSpawn,
        ];
        let dns_grants = [
            Grant::Net { classes: 0, listen_ports: [0, 0, 0, 0], udp_port: 53 },
            Grant::VfsScope { scope: crate::vfs::ScopeKind::Zones },
        ];
        let h = spawn_with(code(Prog::AfriHttpd), &[], &http_grants, true);
        let d = spawn_with(code(Prog::AfriDns), &[], &dns_grants, true);
        if h.is_none() || d.is_none() {
            crate::kprintln!("[afrimail] could not spawn afri-httpd/afri-dns");
            let _ = run_all();
            return;
        }
        want_end = 3;
    }

    let listen = if mode == 1 || mode == 2 { [25, 465, 993, 0] } else { [0, 0, 0, 0] };
    let net_grant = if relay {
        Grant::NetMulti {
            classes: 0b1_1111,
            listen_ports: listen,
            udp_port: 0,
            egress: crate::afriwall::EgressPolicy::FullWan,
        }
    } else {
        Grant::Net { classes: 0, listen_ports: listen, udp_port: 0 }
    };
    let mail_grants = [
        net_grant,
        Grant::VfsScope { scope: crate::vfs::ScopeKind::Mail },
        Grant::VfsScope { scope: crate::vfs::ScopeKind::MailKeys },
        Grant::Random,
        Grant::Time,
    ];
    let Some(mslot) = spawn_with(code(Prog::AfriMail), &[], &mail_grants, true) else {
        crate::kprintln!("[afrimail] could not spawn daemon");
        let _ = run_all();
        return;
    };
    procs()[mslot].frame.rdi = mode;

    AFRIHOST_ACTIVE.store(true, Ordering::Release);
    crate::cpu::tick_gap_reset();
    let ended = run_all();
    AFRIHOST_ACTIVE.store(false, Ordering::Release);
    let gap_us = crate::cpu::tick_gap_max_us();
    let (l, c, u) = crate::virtio::srv_stats();
    let s3_open = crate::virtio::s3_open_count();
    let frames1 = frame::used_frames();
    let ok = ended == want_end && frames0 == frames1 && l == 0 && c == 0 && u == 0 && s3_open == 0;
    crate::kprintln!(
        "[afrimail] {} ended; sockets open {}/{}/{}; frames {}->{} ({})",
        ended,
        l,
        c,
        u,
        frames0,
        frames1,
        if ok { "ok" } else { "WRONG" }
    );
    crate::kprintln!("[afrimail] max tick gap: {} us", gap_us);
}

/// Test-rig command (`fw_cfg opt/afrisovera/test-grants` only): seed `/etc/afrihost/cluster`
/// and `/srv/drive/backup` (`data`, `mutate1`, `mutate2`, `fill75`) on `v1()`.
pub fn afrisync_seed(arg: &str) {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        crate::kprintln!("[afrisync] seed refused: requires fw_cfg opt/afrisovera/test-grants");
        return;
    }
    let trimmed = arg.trim();
    if crate::vfs::afrisync_seed_v1(trimmed) {
        crate::kprintln!(
            "[afrisync] seeded {}",
            if trimmed.is_empty() { "cluster v1" } else { trimmed }
        );
    } else {
        crate::kprintln!("[afrisync] seed skipped (no mounted v1 disk or fw_cfg)");
    }
}

/// Start ring-3 `userland/afri-sync` (`serve [seal|host]`, `push [seal]`, `seed`, `selftest`, `status`).
pub fn afrisync_run(arg: &str) {
    let trimmed = arg.trim();
    if trimmed == "status" {
        crate::kprintln!(
            "[afrisync] status: port 51822; max_listeners={}; active={}",
            crate::virtio::SRV_MAX_LISTENERS,
            AFRIHOST_ACTIVE.load(Ordering::Relaxed)
        );
        return;
    }
    if let Some(rest) = trimmed.strip_prefix("seed") {
        afrisync_seed(rest.trim());
        return;
    }

    let (mode, flags, with_host) = match trimmed {
        "" | "serve" => (1u64, 0u64, false),
        "serve seal" => (1u64, 1u64, false),
        "serve host" => (1u64, 0u64, true),
        "push" => (2u64, 0u64, false),
        "push seal" => (2u64, 1u64, false),
        "selftest" => (3u64, 0u64, false),
        "verify" => (4u64, 1u64, false),
        _ => {
            crate::kprintln!(
                "afrisync: usage: afrisync serve [seal|host]|push [seal]|seed [data|mutate1|mutate2|fill75]|selftest|verify|status"
            );
            return;
        }
    };

    // SAFETY: single-core shell context before spawning daemons.
    unsafe { SRV_STOP = false };
    let frames0 = frame::used_frames();
    let mut want_end = 1u64;

    if with_host {
        let http_grants = [
            webmail_http_net_grant(),
            Grant::VfsScope { scope: crate::vfs::ScopeKind::Www },
            Grant::VfsScope { scope: crate::vfs::ScopeKind::AcmeChallenge },
            Grant::VfsScope { scope: crate::vfs::ScopeKind::TlsKeys },
            Grant::VfsScope { scope: crate::vfs::ScopeKind::Drive },
            Grant::Random,
            Grant::Time,
            Grant::GateSpawn,
        ];
        let dns_grants = [
            Grant::Net { classes: 0, listen_ports: [0, 0, 0, 0], udp_port: 53 },
            Grant::VfsScope { scope: crate::vfs::ScopeKind::Zones },
        ];
        let mail_grants = [
            Grant::Net { classes: 0, listen_ports: [25, 465, 993, 0], udp_port: 0 },
            Grant::VfsScope { scope: crate::vfs::ScopeKind::Mail },
            Grant::VfsScope { scope: crate::vfs::ScopeKind::MailKeys },
            Grant::Random,
            Grant::Time,
        ];
        let h = spawn_with(code(Prog::AfriHttpd), &[], &http_grants, true);
        let d = spawn_with(code(Prog::AfriDns), &[], &dns_grants, true);
        let m = spawn_with(code(Prog::AfriMail), &[], &mail_grants, true);
        if let Some(mslot) = m {
            procs()[mslot].frame.rdi = 1;
        }
        if h.is_none() || d.is_none() || m.is_none() {
            crate::kprintln!("[afrisync] could not spawn afrihost co-hosted daemons");
            let _ = run_all();
            return;
        }
        want_end = 4;
    }

    let sync_grants = [
        Grant::NetMulti {
            classes: 0b00110,
            listen_ports: [51822, 0, 0, 0],
            udp_port: 0,
            egress: crate::afriwall::EgressPolicy::LanOnly,
        },
        Grant::VfsScope { scope: crate::vfs::ScopeKind::DriveSync },
        Grant::VfsScope { scope: crate::vfs::ScopeKind::ClusterKeys },
        Grant::Random,
        Grant::Time,
    ];
    let Some(sslot) = spawn_with(code(Prog::AfriSync), &[], &sync_grants, true) else {
        crate::kprintln!("[afrisync] could not spawn daemon");
        let _ = run_all();
        return;
    };
    procs()[sslot].frame.rdi = mode;
    procs()[sslot].frame.rsi = flags;

    AFRIHOST_ACTIVE.store(true, Ordering::Release);
    AFRISYNC_ACTIVE.store(true, Ordering::Release);
    crate::cpu::tick_gap_reset();
    let ended = run_all();
    AFRISYNC_ACTIVE.store(false, Ordering::Release);
    AFRIHOST_ACTIVE.store(false, Ordering::Release);
    let gap_us = crate::cpu::tick_gap_max_us();
    let (l, c, u) = crate::virtio::srv_stats();
    let s3_open = crate::virtio::s3_open_count();
    let frames1 = frame::used_frames();
    let ok = ended == want_end && frames0 == frames1 && l == 0 && c == 0 && u == 0 && s3_open == 0;
    crate::kprintln!(
        "[afrisync] {} ended; sockets open {}/{}/{}; s3_open {}; frames {}->{} ({})",
        ended, l, c, u, s3_open, frames0, frames1, if ok { "ok" } else { "WRONG" }
    );
    crate::kprintln!("[afrisync] max tick gap: {} us", gap_us);
}

/// Test-rig command (`fw_cfg opt/afrisovera/test-grants` only): seed `/etc/afrihost/cluster`
/// and `/srv/ai/models/asili-tiny.afriw` (or `corrupt`) on `v1()`.
pub fn afriai_seed(arg: &str) {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        crate::kprintln!("[afriai] seed refused: requires fw_cfg opt/afrisovera/test-grants");
        return;
    }
    let trimmed = arg.trim();
    if crate::vfs::afriai_seed_v1(trimmed) {
        crate::kprintln!(
            "[afriai] seeded {}",
            if trimmed.is_empty() { "model+cluster v1" } else { trimmed }
        );
    } else {
        crate::kprintln!("[afriai] seed skipped (no mounted v1 disk or fw_cfg)");
    }
}

/// Start ring-3 `userland/afri-ai-cluster` (`serve [disabled]`, `ask <ip> [--bad-digest|--over-budget] <prompt>`,
/// `seed [corrupt]`, `selftest`, `status`). Background workers are marked `set_bg_workload(pid, true)` (ZL-1).
pub fn afriai_run(arg: &str) {
    let trimmed = arg.trim();
    if trimmed == "status" {
        crate::kprintln!(
            "[afriai] status: port 51823; active={}; jobs={}; paired_peers={}",
            AFRI_AI_ACTIVE.load(Ordering::Relaxed),
            AFRI_AI_JOBS.load(Ordering::Relaxed),
            crate::vfs::africloud_peer_count(),
        );
        return;
    }
    if let Some(rest) = trimmed.strip_prefix("seed") {
        afriai_seed(rest.trim());
        return;
    }

    let (mode, rsi_val, rdx_val, rcx_val, prompt_bytes): (u64, u64, u64, u64, &[u8]) = if trimmed == "selftest" {
        (3, 0, 0, 0, &[])
    } else if trimmed == "" || trimmed == "serve" {
        (1, 0, 0, 0, &[])
    } else if trimmed == "serve disabled" {
        (1, 1, 0, 0, &[])
    } else if let Some(rest) = trimmed.strip_prefix("ask") {
        let mut r = rest.trim();
        let Some((ip_s, after_ip)) = r.split_once(' ') else {
            crate::kprintln!("afriai: usage: afriai ask <ip> [--bad-digest|--over-budget] <prompt>");
            return;
        };
        let mut octs = [0u8; 4];
        let mut parts = ip_s.split('.');
        let mut valid_ip = true;
        for slot in &mut octs {
            match parts.next().and_then(|p| p.parse::<u8>().ok()) {
                Some(v) => *slot = v,
                None => {
                    valid_ip = false;
                    break;
                }
            }
        }
        if !valid_ip || parts.next().is_some() {
            crate::kprintln!("[afriai] ask: invalid peer IP");
            return;
        }
        r = after_ip.trim_start();
        let mut flags = 0u64;
        if let Some(next_r) = r.strip_prefix("--bad-digest") {
            flags = 1;
            r = next_r.trim_start();
        } else if let Some(next_r) = r.strip_prefix("--over-budget") {
            flags = 2;
            r = next_r.trim_start();
        }
        if r.is_empty() || r.len() > 2048 {
            crate::kprintln!("[afriai] ask: prompt must be 1..=2048 bytes");
            return;
        }
        (2, u32::from_be_bytes(octs) as u64, r.len() as u64, flags, r.as_bytes())
    } else {
        crate::kprintln!(
            "afriai: usage: afriai serve [disabled]|ask <ip> [--bad-digest|--over-budget] <prompt>|seed [corrupt]|selftest|status"
        );
        return;
    };

    // SAFETY: single-core shell context before spawning daemon.
    unsafe { SRV_STOP = false };
    let frames0 = frame::used_frames();
    let net_grant = Grant::NetMulti {
        classes: 0b00110,
        listen_ports: [51823, 0, 0, 0],
        udp_port: 0,
        egress: crate::afriwall::EgressPolicy::LanOnly,
    };
    let ai_slot = if !prompt_bytes.is_empty() {
        let grants = [
            net_grant,
            Grant::VfsScope { scope: crate::vfs::ScopeKind::AiModels },
            Grant::VfsScope { scope: crate::vfs::ScopeKind::ClusterKeys },
            Grant::Random,
            Grant::Time,
            Grant::Bundle { bytes: prompt_bytes },
        ];
        spawn_with(code(Prog::AfriAiCluster), &[], &grants, true)
    } else {
        let grants = [
            net_grant,
            Grant::VfsScope { scope: crate::vfs::ScopeKind::AiModels },
            Grant::VfsScope { scope: crate::vfs::ScopeKind::ClusterKeys },
            Grant::Random,
            Grant::Time,
        ];
        spawn_with(code(Prog::AfriAiCluster), &[], &grants, true)
    };
    let Some(aslot) = ai_slot else {
        crate::kprintln!("[afriai] could not spawn daemon");
        let _ = run_all();
        return;
    };
    procs()[aslot].frame.rdi = mode;
    procs()[aslot].frame.rsi = rsi_val;
    procs()[aslot].frame.rdx = rdx_val;
    procs()[aslot].frame.rcx = rcx_val;
    set_bg_workload(aslot, true);
    crate::kprintln!("[afriai] spawned mode={} bg_workload=true", mode);

    if mode == 1 {
        AFRI_AI_ACTIVE.store(true, Ordering::Release);
    }
    crate::cpu::tick_gap_reset();
    let ended = run_all();
    if mode == 1 {
        AFRI_AI_ACTIVE.store(false, Ordering::Release);
    }
    let gap_us = crate::cpu::tick_gap_max_us();
    let (l, c, u) = crate::virtio::srv_stats();
    let s3_open = crate::virtio::s3_open_count();
    let frames1 = frame::used_frames();
    let ok = ended == 1 && frames0 == frames1 && l == 0 && c == 0 && u == 0 && s3_open == 0;
    crate::kprintln!(
        "[afriai] {} ended; sockets open {}/{}/{}; s3_open {}; frames {}->{} ({})",
        ended, l, c, u, s3_open, frames0, frames1, if ok { "ok" } else { "WRONG" }
    );
    crate::kprintln!("[afriai] max tick gap: {} us", gap_us);
}

/// Test-rig command (`fw_cfg opt/afrisovera/test-grants` only): seed `/etc/afrihost/relay/`
/// (key material, ACL, relay.conf, domains.txt, epoch.dat) on the mounted `afrifs` V3 disk.
pub fn afriingress_seed() {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        crate::kprintln!("[afrirelay] seed refused: requires fw_cfg opt/afrisovera/test-grants");
        return;
    }
    if crate::vfs::afrirelay_seed_v1() {
        crate::kprintln!("[afrirelay] seeded relay v1");
    } else {
        crate::kprintln!("[afrirelay] seed skipped (no mounted v1 disk or fw_cfg)");
    }
}

/// Start ring-3 `userland/afri-relay` (`edge` = public Edge Relay on `:443/:80/:4401` with zero TLS keys,
/// or `connector` = CGNAT Private Server outbound tunnel + local `afri-httpd` and `afri-dns`).
pub fn afrirelay_run(mode_str: &str) {
    let mode_arg = match mode_str.trim() {
        "edge" => 1u64,
        "connector" => 2u64,
        _ => {
            crate::kprintln!("afrirelay: usage: afrirelay edge|connector|seed");
            return;
        }
    };
    // SAFETY: single-core shell context before spawning daemons.
    unsafe { SRV_STOP = false };
    let frames0 = frame::used_frames();
    let mut want_end = 1u64;
    if mode_arg == 1 {
        let edge_grants = [
            Grant::NetMulti {
                classes: 0,
                listen_ports: [443, 80, 4401, 0],
                udp_port: 0,
                egress: crate::afriwall::EgressPolicy::Offline,
            },
            Grant::VfsScope { scope: crate::vfs::ScopeKind::Relay },
            Grant::Random,
            Grant::Time,
        ];
        let Some(rslot) = spawn_with(code(Prog::AfriRelay), &[], &edge_grants, true) else {
            crate::kprintln!("[afrirelay] could not spawn edge relay");
            let _ = run_all();
            return;
        };
        procs()[rslot].frame.rdi = 1;
    } else {
        if mode_arg == 2 {
            let http_grants = [
                Grant::Net { classes: 0, listen_ports: [80, 443, 0, 0], udp_port: 0 },
                Grant::VfsScope { scope: crate::vfs::ScopeKind::Www },
                Grant::VfsScope { scope: crate::vfs::ScopeKind::AcmeChallenge },
                Grant::VfsScope { scope: crate::vfs::ScopeKind::TlsKeys },
                Grant::VfsScope { scope: crate::vfs::ScopeKind::Drive },
                Grant::Random,
                Grant::Time,
                Grant::GateSpawn,
            ];
            let dns_grants = [
                Grant::Net { classes: 0, listen_ports: [0, 0, 0, 0], udp_port: 53 },
                Grant::VfsScope { scope: crate::vfs::ScopeKind::Zones },
            ];
            let h = spawn_with(code(Prog::AfriHttpd), &[], &http_grants, true);
            let d = spawn_with(code(Prog::AfriDns), &[], &dns_grants, true);
            if h.is_none() || d.is_none() {
                crate::kprintln!("[afrirelay] could not spawn local afrihost daemons");
                let _ = run_all();
                return;
            }
            want_end = 3;
        }
        let conn_grants = [
            Grant::NetMulti {
                classes: 0b1_1111,
                listen_ports: [0, 0, 0, 0],
                udp_port: 0,
                egress: crate::afriwall::EgressPolicy::FullWan,
            },
            Grant::VfsScope { scope: crate::vfs::ScopeKind::Relay },
            Grant::Random,
            Grant::Time,
        ];
        let Some(rslot) = spawn_with(code(Prog::AfriRelay), &[], &conn_grants, true) else {
            crate::kprintln!("[afrirelay] could not spawn connector relay");
            let _ = run_all();
            return;
        };
        procs()[rslot].frame.rdi = mode_arg;
    }
    AFRIHOST_ACTIVE.store(true, Ordering::Release);
    crate::cpu::tick_gap_reset();
    let ended = run_all();
    AFRIHOST_ACTIVE.store(false, Ordering::Release);
    let gap_us = crate::cpu::tick_gap_max_us();
    let (l, c, u) = crate::virtio::srv_stats();
    let s3_open = crate::virtio::s3_open_count();
    let frames1 = frame::used_frames();
    let ok = ended == want_end && frames0 == frames1 && l == 0 && c == 0 && u == 0 && s3_open == 0;
    crate::kprintln!(
        "[afrirelay] {} ended; sockets open {}/{}/{}; s3_open {}; frames {}->{} ({})",
        ended, l, c, u, s3_open, frames0, frames1, if ok { "ok" } else { "WRONG" }
    );
    crate::kprintln!("[afrihost] max tick gap: {} us", gap_us);
}

/// Start ring-3 `afri-dhcpd` (`Grant::LanDhcpRa` ONLY, optionally alongside `afri-httpd` and `afri-dns`).
/// Stops cleanly on Ctrl+C (`E_CANCELED`) and verifies zero leaked sockets or frames.
pub fn afrispot_run(with_host: bool) {
    if !crate::virtio::afrispot_enabled() && !crate::virtio::afrispot_enable() {
        return;
    }
    // SAFETY: single-core shell context before spawning daemons.
    unsafe { SRV_STOP = false };
    let frames0 = frame::used_frames();
    let dhcp_grants = [Grant::LanDhcpRa];
    let d = spawn_with(code(Prog::AfriDhcpd), &[], &dhcp_grants, true);
    let mut want_end = 1u64;
    if d.is_none() {
        crate::kprintln!("[afrispot] could not spawn afri-dhcpd");
        let _ = run_all();
        return;
    }
    if with_host {
        let http_grants = [
            Grant::Net { classes: 0, listen_ports: [80, 0, 0, 0], udp_port: 0 },
            Grant::VfsScope { scope: crate::vfs::ScopeKind::Www },
            Grant::VfsScope { scope: crate::vfs::ScopeKind::AcmeChallenge },
            Grant::VfsScope { scope: crate::vfs::ScopeKind::Www },
            Grant::VfsScope { scope: crate::vfs::ScopeKind::Drive },
        ];
        let dns_grants = [
            Grant::Net { classes: 0, listen_ports: [0, 0, 0, 0], udp_port: 53 },
            Grant::VfsScope { scope: crate::vfs::ScopeKind::Zones },
        ];
        let h = spawn_with(code(Prog::AfriHttpd), &[], &http_grants, true);
        let n = spawn_with(code(Prog::AfriDns), &[], &dns_grants, true);
        if h.is_none() || n.is_none() {
            crate::kprintln!("[afrispot] could not spawn afrihost daemons");
            let _ = run_all();
            AFRIHOST_ACTIVE.store(false, Ordering::Release);
            return;
        }
        want_end = 3;
        AFRIHOST_ACTIVE.store(true, Ordering::Release);
        crate::kprintln!("[afrispot] cloud host active: {}", afrihost_active());
    }
    crate::cpu::tick_gap_reset();
    let ended = run_all();
    AFRIHOST_ACTIVE.store(false, Ordering::Release);
    let gap_us = crate::cpu::tick_gap_max_us();
    let (l, c, u) = crate::virtio::srv_stats();
    let frames1 = frame::used_frames();
    let ok = ended == want_end && frames0 == frames1 && l == 0 && c == 0 && u == 0;
    crate::kprintln!(
        "[afrispot] {} ended; sockets open {}/{}/{}; frames in use {} before and {} after ({})",
        ended, l, c, u, frames0, frames1, if ok { "ok" } else { "WRONG" }
    );
    crate::kprintln!("[afrihost] max tick gap: {} us", gap_us);
}

fn normalize_pair_code_arg(s: &str) -> Option<[u8; 8]> {
    const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let mut out = [0u8; 8];
    let mut n = 0usize;
    for b in s.bytes() {
        if matches!(b, b'-' | b' ' | b'\t') {
            continue;
        }
        let up = b.to_ascii_uppercase();
        if !CROCKFORD.contains(&up) || n >= 8 {
            return None;
        }
        out[n] = up;
        n += 1;
    }
    if n == 8 { Some(out) } else { None }
}

fn africloud_kernel_selftest() -> bool {
    use crate::afriwall::{AfriWall, AfriWallVerdict, DropReason, Zone, PROTO_UDP};
    use crate::vfs::{scope_rename, ScopeErr, ScopeKind};

    let mut wall_ok = false;
    if let Some(mut fw) = AfriWall::try_new([10, 0, 2, 15], [192, 168, 10, 1], [192, 168, 10, 0], [255, 255, 255, 0]) {
        fw.set_local_service(PROTO_UDP, 51821, true);
        let mk_udp = |sip: [u8; 4], dip: [u8; 4], vlan: Option<u16>| -> alloc::vec::Vec<u8> {
            let mut f = alloc::vec![0u8; if vlan.is_some() { 4 } else { 0 } + 14 + 20 + 8 + 22];
            f[0..6].copy_from_slice(&[0xFF; 6]);
            f[6..12].copy_from_slice(&[0x52, 0x54, 0x00, 1, 2, 3]);
            let mut o = 12usize;
            if let Some(vid) = vlan {
                f[o..o + 2].copy_from_slice(&[0x81, 0x00]);
                f[o + 2..o + 4].copy_from_slice(&vid.to_be_bytes());
                o += 4;
            }
            f[o..o + 2].copy_from_slice(&[0x08, 0x00]);
            let ip = o + 2;
            f[ip] = 0x45;
            let tot = (20 + 8 + 22) as u16;
            f[ip + 2..ip + 4].copy_from_slice(&tot.to_be_bytes());
            f[ip + 8] = 64;
            f[ip + 9] = PROTO_UDP;
            f[ip + 12..ip + 16].copy_from_slice(&sip);
            f[ip + 16..ip + 20].copy_from_slice(&dip);
            let ck = crate::afriwall::inet_checksum(&f[ip..ip + 20]);
            f[ip + 10..ip + 12].copy_from_slice(&ck.to_be_bytes());
            let l4 = ip + 20;
            f[l4..l4 + 2].copy_from_slice(&51821u16.to_be_bytes());
            f[l4 + 2..l4 + 4].copy_from_slice(&51821u16.to_be_bytes());
            f[l4 + 4..l4 + 6].copy_from_slice(&(8u16 + 22).to_be_bytes());
            f
        };
        let lan_bcast = fw.eval_packet(Zone::Lan, &mk_udp([192, 168, 10, 20], [255, 255, 255, 255], None), 1000, 1);
        let lan_dir = fw.eval_packet(Zone::Lan, &mk_udp([192, 168, 10, 20], [192, 168, 10, 255], None), 1001, 1);
        let wan_bcast = fw.eval_packet(Zone::Wan, &mk_udp([93, 184, 216, 34], [255, 255, 255, 255], None), 1002, 1);
        let guest_bcast = fw.eval_packet(Zone::Guest, &mk_udp([192, 168, 60, 10], [255, 255, 255, 255], Some(20)), 1003, 1);
        let iot_bcast = fw.eval_packet(Zone::IoT, &mk_udp([192, 168, 70, 10], [255, 255, 255, 255], Some(30)), 1004, 1);
        wall_ok = lan_bcast == AfriWallVerdict::PassLocal
            && lan_dir == AfriWallVerdict::PassLocal
            && matches!(wan_bcast, AfriWallVerdict::Drop(DropReason::DefaultDenyWan))
            && matches!(guest_bcast, AfriWallVerdict::Drop(DropReason::EgressPolicyDenied))
            && matches!(iot_bcast, AfriWallVerdict::Drop(DropReason::EgressPolicyDenied));
    }

    let ren_ok = scope_rename(ScopeKind::ClusterKeysWrite, "node.sk", "node.bak") == Err(ScopeErr::RoFs)
        && scope_rename(ScopeKind::ClusterKeysWrite, "peers.db", "node.sk") == Err(ScopeErr::RoFs);

    let mut rbuf = *b"afrisovera> africloud join SECR-ET99\nPAIR_CODE=SECR-ET99\nCLUSTER_KEY=DEADBEEF\nnode.sk=CAFEBABE\nafrisovera> africloud status\n";
    crate::report::mask_all(&mut rbuf);
    let mask_ok = !rbuf.windows(8).any(|w| w == b"SECR-ET9")
        && !rbuf.windows(8).any(|w| w == b"DEADBEEF")
        && !rbuf.windows(8).any(|w| w == b"CAFEBABE")
        && rbuf.windows(16).any(|w| w == b"africloud status");

    crate::kprintln!(
        "[africloud] kernel selftest: afriwall_51821={} node_sk_rename_rofs={} report_mask={}",
        wall_ok, ren_ok, mask_ok
    );
    wall_ok && ren_ok && mask_ok
}

/// Start ring-3 `userland/afri-pair` for `AFR-0013` one-step pairing (`pair` / `join <code>` / `serve`).
pub fn africloud_run(arg_str: &str) {
    let trimmed = arg_str.trim();
    if trimmed == "status" {
        let (ip, mask, gw, flags) = crate::virtio::net_local_ip_info();
        let peers = crate::vfs::africloud_peer_count();
        crate::kprintln!(
            "[africloud] status: peers={} lan={}.{}.{}.{} mask={}.{}.{}.{} gw={}.{}.{}.{} flags={:#x}",
            peers,
            ip[0], ip[1], ip[2], ip[3],
            mask[0], mask[1], mask[2], mask[3],
            gw[0], gw[1], gw[2], gw[3],
            flags
        );
        return;
    }
    if trimmed == "peers" {
        crate::kprintln!("[africloud] paired_peers={}", crate::vfs::africloud_peer_count());
        return;
    }
    if trimmed == "seed" {
        if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
            crate::kprintln!("[africloud] seed refused: requires fw_cfg opt/afrisovera/test-grants");
            return;
        }
        if crate::vfs::africloud_seed_v1() {
            crate::kprintln!("[africloud] seeded cluster v1");
        } else {
            crate::kprintln!("[africloud] seed skipped (no mounted v1 disk or fw_cfg files)");
        }
        return;
    }

    let (mode, rsi_val) = if trimmed == "pair" {
        (1u64, 0u64)
    } else if let Some(rest) = trimmed.strip_prefix("join ") {
        let Some(norm) = normalize_pair_code_arg(rest.trim()) else {
            crate::kprintln!("[africloud] invalid pairing code (expected 8 Crockford Base32 chars XXXX-XXXX)");
            return;
        };
        (2u64, u64::from_le_bytes(norm))
    } else if trimmed == "serve" {
        (3u64, 0u64)
    } else if trimmed == "selftest" {
        if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
            crate::kprintln!("[africloud] selftest refused: requires fw_cfg opt/afrisovera/test-grants");
            return;
        }
        if !africloud_kernel_selftest() {
            crate::kprintln!("[africloud] kernel selftest FAILED");
            return;
        }
        (4u64, 0u64)
    } else {
        crate::kprintln!("africloud: usage: africloud pair | join <code> | serve | status | peers | seed | selftest");
        return;
    };

    // SAFETY: single-core shell context before spawning daemon.
    unsafe { SRV_STOP = false };
    let frames0 = frame::used_frames();
    let net_grant = Grant::NetMulti {
        classes: 0b0_0110, // EgressPolicy::LanOnly
        listen_ports: [4400, 0, 0, 0],
        udp_port: 51821,
        egress: crate::afriwall::EgressPolicy::LanOnly,
    };
    let slot_opt = if mode == 4 {
        let grants = [
            net_grant,
            Grant::VfsScope { scope: crate::vfs::ScopeKind::ClusterKeysWrite },
            Grant::Random,
            Grant::Time,
            Grant::VfsScope { scope: crate::vfs::ScopeKind::ClusterKeys },
        ];
        spawn_with(code(Prog::AfriPair), &[], &grants, true)
    } else {
        let grants = [
            net_grant,
            Grant::VfsScope { scope: crate::vfs::ScopeKind::ClusterKeysWrite },
            Grant::Random,
            Grant::Time,
        ];
        spawn_with(code(Prog::AfriPair), &[], &grants, true)
    };
    let Some(slot) = slot_opt else {
        crate::kprintln!("[africloud] could not spawn afri-pair");
        let _ = run_all();
        return;
    };
    procs()[slot].frame.rdi = mode;
    procs()[slot].frame.rsi = rsi_val;

    AFRIHOST_ACTIVE.store(true, Ordering::Release);
    crate::cpu::tick_gap_reset();
    let ended = run_all();
    AFRIHOST_ACTIVE.store(false, Ordering::Release);
    let gap_us = crate::cpu::tick_gap_max_us();
    let (l, c, u) = crate::virtio::srv_stats();
    let s3_open = crate::virtio::s3_open_count();
    let frames1 = frame::used_frames();
    let ok = ended == 1 && frames0 == frames1 && l == 0 && c == 0 && u == 0 && s3_open == 0;
    crate::kprintln!(
        "[africloud] {} ended; sockets open {}/{}/{}; s3_open {}; frames {}->{} ({})",
        ended, l, c, u, s3_open, frames0, frames1, if ok { "ok" } else { "WRONG" }
    );
    crate::kprintln!("[africloud] max tick gap: {} us", gap_us);
}

/// Test-rig command (`fw_cfg opt/afrisovera/test-grants` only): spawn ring-3 `Prog::WallEgress`
/// sequentially under all 4 `EgressPolicy` modes (Offline, LanOnly, AllowlistCidrs, FullWan)
/// to prove `ip_class` bit 4 (`100.64.0.0/10`) and capability egress enforcement on live wire.
pub fn afriwall_egress_test() {
    use crate::afriwall::{CidrRule, EgressPolicy, PROTO_MASK_TCP};

    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        crate::kprintln!("[afriwall] egresstest refused: requires fw_cfg opt/afrisovera/test-grants");
        return;
    }
    let frames0 = frame::used_frames();
    let allow = EgressPolicy::allowlist(&[
        CidrRule::new([10, 0, 2, 2], 32, 18086, 18086, PROTO_MASK_TCP),
        CidrRule::new([100, 64, 1, 0], 24, 80, 80, PROTO_MASK_TCP),
    ]);
    let cases = [
        ("offline", EgressPolicy::Offline),
        ("lan-only", EgressPolicy::LanOnly),
        ("allowlist", allow),
        ("full-wan", EgressPolicy::FullWan),
    ];
    let mut ended = 0u64;
    for (name, policy) in cases {
        crate::kprintln!("[afriwall] egresstest policy={}", name);
        let grants = [Grant::NetEgress {
            classes: policy.grant_classes(),
            listen_ports: [0, 0, 0, 0],
            udp_port: 0,
            egress: policy,
        }];
        if spawn_with(code(Prog::WallEgress), &[], &grants, false).is_none() {
            crate::kprintln!("[afriwall] egresstest FAIL: spawn {}", name);
            let _ = run_all();
            return;
        }
        ended += run_all();
    }
    let frames1 = frame::used_frames();
    crate::kprintln!(
        "[afriwall] egresstest: DONE ended={} frames {}->{} ({})",
        ended,
        frames0,
        frames1,
        if ended == 4 && frames0 == frames1 { "ok" } else { "WRONG" }
    );
}

/// Pages every process's objects hold in reservation now, and the last 1 MiB and 16 MiB map times (us), for `ps`
/// and pc-perf.
pub fn vmo_stats() -> (usize, u64, u64) {
    (VMO_RESERVED.load(Ordering::Relaxed), VMO_BENCH_1M.load(Ordering::Relaxed), VMO_BENCH_16M.load(Ordering::Relaxed))
}

const SCHED_WINDOW: u8 = 10;
const SCHED_BG_CAP: u8 = 3;
static mut SCHED_WINDOW_TICKS: u8 = 0;
static mut SCHED_BG_TICKS: u8 = 0;
static mut SCHED_FG_TICKS: u8 = 0;
static mut HAS_BG_WORKLOAD: bool = false;
static mut ZL_TRACK_BG_SLOT: Option<usize> = None;
static mut ZL_FG_SNAP: (u64, u64) = (0, 0);
static mut VAULT: Option<alloc::boxed::Box<crate::zvault::PageVault>> = None;

fn vault_mut() -> &'static mut crate::zvault::PageVault {
    // SAFETY: single core, kernel / trap handler context.
    let slot = unsafe { &mut *core::ptr::addr_of_mut!(VAULT) };
    if slot.is_none() {
        *slot = Some(alloc::boxed::Box::new(crate::zvault::PageVault::new()));
    }
    slot.as_mut().expect("PageVault allocated")
}

pub fn vault_slots_used() -> usize {
    // SAFETY: single core.
    unsafe { (*core::ptr::addr_of!(VAULT)).as_ref().map_or(0, |v| v.slots_used()) }
}

fn vault_drop_slot(pid: u16, key: u64) {
    // SAFETY: single core.
    unsafe {
        if let Some(ref mut v) = *core::ptr::addr_of_mut!(VAULT) {
            let _ = v.drop_slot(pid, key, &mut crate::drbg::wipe);
        }
    }
}

fn vault_purge_pid(pid: u16) {
    // SAFETY: single core.
    unsafe {
        if let Some(ref mut v) = *core::ptr::addr_of_mut!(VAULT) {
            let _ = v.purge_pid(pid, &mut crate::drbg::wipe);
        }
    }
}

fn vault_drop_if_empty() {
    // SAFETY: single core.
    unsafe {
        if let Some(ref mut v) = *core::ptr::addr_of_mut!(VAULT) {
            if v.slots_used() == 0 {
                let _ = v.wipe_all(&mut crate::drbg::wipe);
                *core::ptr::addr_of_mut!(VAULT) = None;
            }
        }
    }
}

/// W17-E: unconditionally wipe every parked vault page and drop the vault container cleanly (`AfriFind` wipe).
pub fn wipe_all_vault_pages() -> usize {
    // SAFETY: single core.
    unsafe {
        if let Some(ref mut v) = *core::ptr::addr_of_mut!(VAULT) {
            let n = v.wipe_all(&mut crate::drbg::wipe);
            *core::ptr::addr_of_mut!(VAULT) = None;
            n
        } else {
            0
        }
    }
}

/// Dynamically mark or clear `pid` as a background workload and recompute `HAS_BG_WORKLOAD`.
pub fn set_bg_workload(pid: usize, bg: bool) {
    if pid >= N {
        return;
    }
    procs()[pid].bg_workload = bg;
    let any = procs().iter().any(|p| p.state != State::Free && p.bg_workload);
    // SAFETY: single core, kernel / trap handler context.
    unsafe { HAS_BG_WORKLOAD = any };
}

/// The next runnable process after `from`, round robin, enforcing the ZL-1 70% foreground / 30%
/// background CPU floor whenever at least one foreground (`!bg_workload`) process is Runnable.
#[inline(always)]
fn next_runnable(from: usize) -> Option<usize> {
    let ps = procs();
    // SAFETY: single core; fast path uses a direct index loop (zero iterator/closure overhead in debug builds).
    if unsafe { !HAS_BG_WORKLOAD } {
        let mut i = from;
        let mut rem = N;
        while rem > 0 {
            i += 1;
            if i == N {
                i = 0;
            }
            if ps[i].state == State::Runnable {
                return Some(i);
            }
            rem -= 1;
        }
        return None;
    }
    let mut any_fg = false;
    let mut k = 0;
    while k < N {
        if ps[k].state == State::Runnable && !ps[k].bg_workload {
            any_fg = true;
            break;
        }
        k += 1;
    }
    if any_fg {
        // SAFETY: single core, scheduler state; keep foreground share >= 70% at every prefix of the
        // 10-tick window by gating background ticks behind `fg * 3 >= (bg + 1) * 7` and `bg < 3`.
        let bg_allowed = unsafe {
            SCHED_BG_TICKS < SCHED_BG_CAP
                && (SCHED_FG_TICKS as u16) * 3 >= (SCHED_BG_TICKS as u16 + 1) * 7
        };
        if !bg_allowed {
            let mut i = from;
            let mut rem = N;
            while rem > 0 {
                i += 1;
                if i == N {
                    i = 0;
                }
                if ps[i].state == State::Runnable && !ps[i].bg_workload {
                    return Some(i);
                }
                rem -= 1;
            }
            return None;
        }
    }
    let mut i = from;
    let mut rem = N;
    while rem > 0 {
        i += 1;
        if i == N {
            i = 0;
        }
        if ps[i].state == State::Runnable {
            return Some(i);
        }
        rem -= 1;
    }
    None
}

/// Leave the current process (already marked as it should be) and resume another; when no
/// process can run, go back to the kernel.
fn switch(f: &mut TrapFrame) {
    // SAFETY: single core, called from a trap handler with interrupts masked.
    let cur = unsafe { CURRENT };
    check_kstack_canary(cur, "switch");
    let ps = procs();
    if ps[cur].state != State::Free {
        ps[cur].frame = *f;
        if ps[cur].personality != PERS_NATIVE {
            tls_save(cur);
        }
    }
    match next_runnable(cur) {
        Some(n) => {
            // SAFETY: as above.
            unsafe { CURRENT = n };
            if n != cur {
                tls_switch(cur, n);
            }
            let ps = procs();
            *f = ps[n].frame;
            mmu::switch_to(ps[n].root);
            use_kstack(n);
        }
        None => {
            // SAFETY: single core, trap handler with interrupts masked.
            if unsafe { (*core::ptr::addr_of!(GATE_JOB)).is_some() } {
                gate_finish(cur, true);
                if let Some(n) = next_runnable(cur) {
                    // SAFETY: as above.
                    unsafe { CURRENT = n };
                    if n != cur {
                        tls_switch(cur, n);
                    }
                    *f = procs()[n].frame;
                    mmu::switch_to(procs()[n].root);
                    use_kstack(n);
                    return;
                }
            }
            let alive = procs()
                .iter()
                .filter(|p| {
                    matches!(
                        p.state,
                        State::BlockedSend | State::BlockedRecv | State::Unstarted | State::InCall | State::WaitChan | State::WaitGate
                    )
                })
                .count();
            if alive > 0 {
                crate::kprintln!("[proc] {} process(es) blocked forever on IPC, a deadlock; stopping them", alive);
            }
            user::back_to_kernel(procs().iter().filter(|p| p.state == State::Dead).count() as u64);
        }
    }
}

/// The capability behind `handle` in the current process, if it grants `right`.
fn cap(handle: u64, right: u8) -> Option<usize> {
    // SAFETY: single core, trap handler.
    let p = &procs()[unsafe { CURRENT }];
    let c = p.caps.get(handle as usize)?;
    (c.valid && c.kind == Kind::Endpoint && c.rights & right != 0).then_some(c.endpoint)
}

/// True if [ptr, ptr+len) lies inside a process's ring-3 range (code, data, stack), so a
/// pointer a program passes cannot make the kernel read or write kernel memory.
/// Every page of the range must be mapped for ring 3 in the CALLER's space: the range has
/// holes (between code, data and stack), and a kernel copy into one would fault.
fn user_range(ptr: u64, len: u64) -> bool {
    let Some(end) = ptr.checked_add(len) else { return false };
    // either between USER_BASE and the stack top, or inside the map area (AFR-0001 7.6); the page walk below then
    // refuses a guard page or a hole
    let low = ptr >= mmu::USER_BASE && end <= STACK_TOP;
    let mapped = ptr >= MAP_LO && end <= MAP_HI;
    if !low && !mapped {
        return false;
    }
    // SAFETY: single core, inside the caller's system call.
    let root = procs()[unsafe { CURRENT }].root;
    let mut pg = ptr & !0xFFF;
    while pg < end.max(ptr + 1) {
        if !mmu::user_mapped_in(root, pg) {
            return false;
        }
        pg += 4096;
    }
    true
}

#[inline(never)]
fn sys_ai(pid: usize, f: &mut TrapFrame) {
    // the prompt and the reply live in the CALLER's memory: only its own ring-3 range
    let (pp, pl, op, oc) = (f.rdi, f.rsi.min(128), f.rdx, f.rcx.min(256));
    // and every byte moves through the one door (pc/uaccess.rs): the whole reply buffer is checked writable
    // before the responder runs, so a refusal never depends on how long the reply is
    let mut pb = [0u8; 128];
    let mut ob = [0u8; 256];
    if !user_range(pp, pl)
        || !user_range(op, oc)
        || !crate::uaccess::user_pages_ok(op, oc, true)
        || crate::uaccess::from_user(pp, &mut pb[..pl as usize]).is_err()
    {
        f.rax = EPERM;
    } else {
        let n = crate::nia::respond(&pb[..pl as usize], &mut ob).min(oc as usize);
        f.rax = match crate::uaccess::to_user(op, &ob[..n]) {
            Ok(()) => n as u64,
            Err(_) => EPERM,
        };
    }
}

#[inline(never)]
fn sys_speak(pid: usize, f: &mut TrapFrame) {
    let (tp, tl) = (f.rdi, f.rsi.min(160));
    let mut tb = [0u8; 160];
    if !user_range(tp, tl) || crate::uaccess::from_user(tp, &mut tb[..tl as usize]).is_err() {
        f.rax = EPERM;
    } else {
        let msg = core::str::from_utf8(&tb[..tl as usize]).unwrap_or("?");
        if procs()[pid].private {
            crate::uart::print_private("a private program", format_args!("    [asili voice @EL0] speaking: \"{}\"\n", msg));
        } else {
            crate::kprintln!("    [asili voice @EL0] speaking: \"{}\"", msg);
        }
        f.rax = 0;
    }
}

pub fn syscall(f: &mut TrapFrame) {
    // SAFETY: single core, trap handler.
    let pid = unsafe { CURRENT };
    free_deferred_kstack(pid);
    if procs()[pid].personality != PERS_NATIVE {
        // AFR-0001 7.7: a foreign process never reaches the Mansa table, whatever it puts in rax
        crate::foreign::int80_refused(pid, f);
        procs()[pid].state = State::Dead;
        ended(pid); // one way out for every process (a foreign one holds no window or connection)
        let p = procs()[pid].personality;
        if let Some(b) = crate::foreign::ended_by_fault(pid, p, 0x80, 0, 0, f.rip, f.rsp) {
            wake_bridge(b);
        }
        switch(f);
        return;
    }
    // AFR-0001 7.7: for a bridge, 24 is wait_one (bridge_call) and the v0 window calls 20 to 23 do not exist; for every
    // other process nothing here changes. "Bridge" is fixed at spawn, never "has a partner now" (the architect's term 1)
    if procs()[pid].bridge {
        if bridge_call(pid, f) {
            return;
        }
        if (SYS_WIN_CREATE..SYS_WIN_GETKEY).contains(&f.rax) {
            f.rax = err(E_NOSYS);
            return;
        }
    }
    match f.rax {
        SYS_EXIT => {
            crate::kprintln!("[P{}] exit {}", pid, f.rdi);
            LAST_EXIT.store(f.rdi, core::sync::atomic::Ordering::Relaxed);
            // SAFETY: single core, trap handler.
            unsafe {
                if let Some(bg) = ZL_TRACK_BG_SLOT {
                    if !procs()[pid].bg_workload && ZL_FG_SNAP == (0, 0) {
                        ZL_FG_SNAP = (procs()[pid].slices, procs()[bg].slices);
                    }
                }
            }
            procs()[pid].state = State::Dead;
            ended(pid);
            switch(f);
        }
        SYS_CELL_OPEN => {
            f.rax = cell_open(pid, f.rdi, f.rsi, f.rdx);
            if f.rax == 0 {
                wd_beat(pid);
            }
        }
        SYS_CELL_PUT => {
            wd_beat(pid);
            f.rax = cell_put(pid, f.rdi, f.rsi, f.rdx, f.rcx, f.r8);
        }
        SYS_CELL_PUT_TEXT => {
            wd_beat(pid);
            f.rax = cell_put_text(pid, f.rdi, f.rsi, f.rdx, f.rcx, f.r8);
        }
        SYS_CELL_CURSOR => {
            wd_beat(pid);
            f.rax = match cell_handle(pid, f.rdi, true) {
                Err(e) => err(e),
                Ok(_) => desk_result(on_desk(|| {
                    crate::desk::app_cell_cursor(crate::desk::cell_abi::WIN, f.rsi as i32, f.rdx as i32, f.rcx as i32)
                })),
            }
        }
        SYS_CELL_SIZE => {
            f.rax = match cell_handle(pid, f.rdi, true) {
                Err(e) => err(e),
                Ok(_) => desk_result(on_desk(|| crate::desk::app_cell_size(crate::desk::cell_abi::WIN))),
            }
        }
        SYS_CELL_EVENT => {
            cell_event(pid, f.rdi, f.rsi as i64, f);
            return;
        }
        SYS_TEST_RAWREAD => {
            f.rax = if crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
                // SAFETY: deliberate, test rig only: the caller's own code page, present in its space; SMAP must
                // stop this read. // uaccess: the AC test itself (suite pc-userptr)
                unsafe { core::ptr::read_volatile(CODE_VA as *const u8) as u64 } // uaccess: the AC test itself // c2: a ring-3 address, read on purpose (the SMAP and AC tests)
            } else {
                EPERM
            };
        }
        SYS_TCP_DIAL => {
            let _ = tcp_dial(pid, f, f.rdi, f.rsi, f.rdx, f.rcx as i64);
            return;
        }
        SYS_TCP_SEND => {
            let _ = tcp_send(pid, f, f.rdi, f.rsi, f.rdx);
            return;
        }
        SYS_TCP_RECV => {
            let _ = tcp_recv(pid, f, f.rdi, f.rsi, f.rdx, f.rcx as i64);
            return;
        }
        SYS_TCP_CLOSE => f.rax = tcp_close(pid, f.rdi, f.rsi),
        SYS_DNS_A => f.rax = dns_a(pid, f.rdi, f.rsi, f.rdx, f.rcx as i64),
        SYS_RANDOM_FILL => f.rax = random_fill(pid, f.rdi, f.rsi, f.rdx),
        SYS_TIME_NOW => f.rax = time_now(pid, f.rdi, f.rsi),
        SYS_TCP_LISTEN => f.rax = tcp_listen(pid, f.rdi, f.rsi, f.rdx),
        SYS_TCP_ACCEPT => {
            let _ = tcp_accept(pid, f, f.rdi, f.rsi, f.rdx as i64);
            return;
        }
        SYS_UDP_BIND => f.rax = udp_bind(pid, f.rdi, f.rsi),
        SYS_UDP_RECV_FROM => {
            let _ = udp_recv_from(pid, f, f.rdi, f.rsi, f.rdx, f.rcx, f.r8 as i64);
            return;
        }
        SYS_UDP_SEND_TO => f.rax = udp_send_to(pid, f.rdi, f.rsi, f.rdx, f.rcx),
        SYS_VFS_STAT => f.rax = vfs_stat(pid, f.rdi, f.rsi, f.rdx, f.rcx),
        SYS_VFS_READ => f.rax = vfs_read(pid, f.rdi, f.rsi, f.rdx, f.rcx, f.r8, f.r9),
        SYS_LAN_RA_SEND => f.rax = lan_ra_send(pid, f.rdi, f.rsi, f.rdx, f.rcx),
        SYS_LAN_PD_GET => f.rax = lan_pd_get(pid, f.rdi, f.rsi),
        SYS_VFS_WRITE_AT => f.rax = vfs_write_at(pid, f.rdi, f.rsi, f.rdx, f.rcx, f.r8, f.r9),
        SYS_VFS_DELETE => f.rax = vfs_delete(pid, f.rdi, f.rsi, f.rdx),
        SYS_VFS_LIST => f.rax = vfs_list(pid, f.rdi, f.rsi, f.rdx, f.rcx, f.r8),
        SYS_VFS_MKDIR => f.rax = vfs_mkdir(pid, f.rdi, f.rsi, f.rdx),
        SYS_VFS_RENAME => f.rax = vfs_rename(pid, f.rdi, f.rsi, f.rdx, f.rcx, f.r8),
        SYS_DNS_MX => f.rax = dns_mx(pid, f.rdi, f.rsi, f.rdx, f.rcx, f.r8, f.r9 as i64),
        SYS_AFRIGATE_CALL => {
            let (yielded, rv) = afrigate_call(pid, f, f.rdi, f.rsi, f.rdx, f.rcx, f.r8, f.r9);
            if yielded {
                return;
            }
            f.rax = rv;
        }
        SYS_NET_LOCAL_IP => f.rax = net_local_ip(pid, f.rdi, f.rsi),
        SYS_VFS_STATFS => f.rax = vfs_statfs(pid, f.rdi, f.rsi),
        SYS_CELL_DRAW => {
            wd_beat(pid);
            f.rax = cell_draw(pid, f.rdi, f.rsi, f.rdx);
        }
        SYS_CELL_IMAGE => {
            wd_beat(pid);
            f.rax = cell_image(pid, f.rdi, f.rsi, f.rdx, f.rcx, f.r8);
        }
        SYS_APP_HEARTBEAT => {
            wd_beat(pid);
            f.rax = 0;
        }
        SYS_YIELD => {
            wd_beat(pid);
            f.rax = 0;
            if next_runnable(pid).is_some_and(|n| n != pid) {
                switch(f);
                return;
            }
        }
        SYS_PRINT => {
            if procs()[pid].private {
                crate::uart::print_private("a private program", format_args!("[P{}] {:#x}\n", pid, f.rdi));
            } else {
                crate::kprintln!("[P{}] {:#x}", pid, f.rdi);
            }
            f.rax = 0;
        }
        SYS_PREEMPTED => f.rax = procs()[pid].slices,
        SYS_GETPID => f.rax = pid as u64,
        SYS_CLOCK_MONOTONIC => f.rax = crate::timer::monotonic_ns(),
        SYS_PUTC => {
            let c = f.rdi as u8;
            if gate_capture_putc(pid, c) {
                f.rax = 0;
                return;
            }
            if procs()[pid].line_putc {
                if c == b'\n' {
                    putc_flush(pid);
                } else {
                    let p = &mut procs()[pid];
                    let n = p.putc_len as usize;
                    if n >= p.putc_buf.len() {
                        putc_flush(pid);
                    }
                    let p = &mut procs()[pid];
                    let idx = p.putc_len as usize;
                    if idx < p.putc_buf.len() {
                        p.putc_buf[idx] = c;
                        p.putc_len += 1;
                    }
                }
            } else if procs()[pid].private {
                crate::uart::print_private("a private program", format_args!("{}", c as char));
            } else if c == b'\n' {
                crate::kprintln!();
            } else {
                crate::kprint!("{}", c as char);
            }
            f.rax = 0;
        }
        SYS_TIME => f.rax = crate::cmos::epoch(),
        SYS_AI => sys_ai(pid, f),
        SYS_SPEAK => sys_speak(pid, f),
        SYS_WIN_CREATE => f.rax = crate::tonga::win_create(pid, f.rdi as usize, f.rsi as usize) as u64,
        SYS_WIN_FILL => {
            let (a, b, c) = (f.rdi as usize, f.rsi as usize, f.rdx as usize);
            crate::tonga::win_fill(a, b, c, f.rcx as usize, f.r8 as usize, f.r9 as u32);
            f.rax = 0;
        }
        SYS_WIN_PRESENT => {
            wd_beat(pid);
            crate::tonga::win_present();
            crate::screen::mark();
            f.rax = 0;
        }
        SYS_WIN_TEXT => {
            let (a, b, c) = (f.rdi as usize, f.rsi as usize, f.rdx as usize);
            crate::tonga::win_text(a, b, c, f.rcx as u8, f.r8 as u32);
            f.rax = 0;
        }
        SYS_WIN_GETKEY => {
            // the only, focused app: wait for a key, sleeping on `hlt` with interrupts open
            // so COM1's interrupt can deliver it (the trap gate entered with them off)
            wd_block(pid, true);
            let c = loop {
                if let Some(c) = crate::uart::getc() {
                    break c;
                }
                crate::cpu::sti_hlt(); // `sti; hlt` in one block: a key landing between them cannot wait a tick
                crate::cpu::cli();
            };
            wd_block(pid, false);
            // SAFETY: single core; interrupts are off again here.
            unsafe {
                if EDITING && (0x20..0x7E).contains(&c) && EDIT_LEN < EDIT_BUF.len() {
                    EDIT_BUF[EDIT_LEN] = c;
                    EDIT_LEN += 1;
                }
            }
            f.rax = c as u64;
        }
        SYS_SLEEP => {
            // block the caller ~rdi ms (clamped), measured on the TSC; returns the ms slept. "@EL0" is the shared
            // log's name for user mode (ring 3 here); the registry's sleep-syscall grader reads that line.
            let ms = f.rdi.min(5000);
            wd_block(pid, true);
            let got = sleep_open(ms);
            wd_block(pid, false);
            crate::kprintln!("    [P{} @EL0] slept {}ms (asked {}ms)", pid, got, ms);
            f.rax = got;
        }
        SYS_VMO_CREATE => f.rax = vmo_create(pid, f.rdi),
        SYS_VMO_MAP => f.rax = vmo_map(pid, f.rdi, f.rsi, f.rdx, f.rcx),
        SYS_VMO_UNMAP => f.rax = vmo_unmap(pid, f.rdi, f.rsi),
        SYS_FPROC_MAP => f.rax = res(crate::foreign::fproc_map(pid, f.rdi, f.rsi, f.rdx, f.rcx)),
        SYS_FPROC_UNMAP => f.rax = res(crate::foreign::fproc_unmap(pid, f.rdi, f.rsi, f.rdx)),
        SYS_FPROC_READ => f.rax = res(crate::foreign::fproc_read(pid, f.rdi, f.rsi, f.rdx, f.rcx)),
        SYS_FPROC_WRITE => f.rax = res(crate::foreign::fproc_write(pid, f.rdi, f.rsi, f.rdx, f.rcx)),
        SYS_FPROC_PROTECT => f.rax = res(crate::foreign::fproc_protect(pid, f.rdi, f.rsi, f.rdx, f.rcx)),
        SYS_SEND => match cap(f.rdi, RIGHT_SEND) {
            None => {
                REFUSALS.fetch_add(1, Ordering::Relaxed);
                crate::kprintln!("[P{}] SEND on handle {} refused: no SEND capability", pid, f.rdi);
                f.rax = EPERM;
            }
            Some(e) => {
                let v = f.rsi;
                // a receiver already waiting on THIS endpoint gets the message directly
                let ps = procs();
                let mut r = 0;
                while r < N {
                    if ps[r].state == State::BlockedRecv && ps[r].wait_ep == e {
                        ps[r].frame.rax = v;
                        ps[r].state = State::Runnable;
                        wd_block(r, false);
                        f.rax = 0;
                        return;
                    }
                    r += 1;
                }
                // SAFETY: single core, trap handler.
                let ep = unsafe { &mut (*core::ptr::addr_of_mut!(ENDPOINTS))[e] };
                if !ep.full {
                    *ep = Endpoint { full: true, value: v };
                    f.rax = 0;
                } else {
                    f.rax = 0; // returned when the message is taken
                    ps[pid].pending = v;
                    ps[pid].wait_ep = e;
                    ps[pid].state = State::BlockedSend;
                    wd_block(pid, true);
                    switch(f);
                }
            }
        },
        SYS_RECV => match cap(f.rdi, RIGHT_RECV) {
            None => {
                REFUSALS.fetch_add(1, Ordering::Relaxed);
                crate::kprintln!("[P{}] RECV on handle {} refused: no RECV capability", pid, f.rdi);
                f.rax = EPERM;
            }
            Some(e) => {
                // SAFETY: single core, trap handler.
                let ep = unsafe { &mut (*core::ptr::addr_of_mut!(ENDPOINTS))[e] };
                let ps = procs();
                if ep.full {
                    f.rax = ep.value;
                    ep.full = false;
                    // a sender blocked on THIS endpoint: its message moves into the slot it waited for
                    let mut s = 0;
                    while s < N {
                        if ps[s].state == State::BlockedSend && ps[s].wait_ep == e {
                            *ep = Endpoint { full: true, value: ps[s].pending };
                            ps[s].state = State::Runnable;
                            wd_block(s, false);
                            break;
                        }
                        s += 1;
                    }
                } else {
                    ps[pid].wait_ep = e;
                    ps[pid].state = State::BlockedRecv;
                    wd_block(pid, true);
                    switch(f); // the sender will put the value in our saved rax
                }
            }
        },
        _ => f.rax = EPERM,
    }
}

/// An entry by the `syscall` instruction (cpu.rs syscall_entry). For a native process it is what it was before
/// EFER.SCE: an invalid opcode, at the `syscall` instruction itself. A foreign process's call goes to its bridge.
pub fn syscall_insn(f: &mut TrapFrame) {
    // SAFETY: single core, trap handler.
    let pid = unsafe { CURRENT };
    if procs()[pid].personality == PERS_NATIVE {
        f.rip = f.rip.wrapping_sub(2); // `syscall` is 0F 05; rcx (and the frame's rip) holds the next instruction
        // (rcx and r11 are already overwritten by `syscall` here; harmless while a fault only ends the process, but a
        // future fault that delivers a signal to a native program must not trust them)
        fault(f, 6, 0);
        return;
    }
    match crate::foreign::call(pid, procs()[pid].personality, f) {
        crate::foreign::Outcome::Wait(bridge) => {
            // the CALL is queued: this process waits for the reply, its bridge wakes to read it
            procs()[pid].state = State::InCall;
            wd_block(pid, true);
            wake_bridge(bridge);
            switch(f);
        }
        crate::foreign::Outcome::End => {
            // no bridge (the step 1 selftest's programs): the process ends
            procs()[pid].state = State::Dead;
            ended(pid);
            switch(f);
        }
    }
}

/// Wake a bridge waiting in wait_one: the signals as they are now become its result.
fn wake_bridge(b: usize) {
    if procs()[b].state == State::WaitChan {
        procs()[b].frame.rax = crate::foreign::bridge_signals();
        procs()[b].state = State::Runnable;
        wd_block(b, false);
    }
}

/// `pid` ended: if it was a bridge, its foreign process ends with it (AFR-0001 7.7, no orphans).
fn bridge_gone(pid: usize) {
    if let Some(fs) = crate::foreign::bridge_ended(pid) {
        if !matches!(procs()[fs].state, State::Free | State::Dead) {
            procs()[fs].state = State::Dead;
        }
    }
}

/// Daraja: give back a dead foreign process's memory at once (its frames, page tables and reservation), while its
/// bridge still runs, so nothing is held for the bridge's lifetime (the browser engineer's point, 14 Nov). Only for a
/// space that is not loaded; run_all's clean-up then finds root 0 and nothing to free. Its kernel stack and slot go
/// back at run_all's end, as for every process.
fn reap(slot: usize) {
    let p = &mut procs()[slot];
    if p.state != State::Dead || p.personality == PERS_NATIVE || p.root == 0 || mmu::cr3() & !0xFFF == p.root & !0xFFF {
        return;
    }
    let pages = p.vmo_pages;
    mmu::free_space(p.root);
    VMO_RESERVED.fetch_sub(pages as usize, Ordering::Relaxed);
    p.vmo_pages = 0;
    p.root = 0;
    crate::foreign::forget_memory(slot);
    crate::kprintln!("[daraja] P{} memory given back ({} pages) while its bridge runs", slot, pages);
}

/// The foreign process in `slot` waits for a reply.
pub(crate) fn in_call(slot: usize) -> bool {
    procs()[slot].state == State::InCall
}

/// The foreign process in `slot` has not been started yet.
pub(crate) fn unstarted(slot: usize) -> bool {
    procs()[slot].state == State::Unstarted
}

/// The personality of process `slot`.
pub(crate) fn personality_of(slot: usize) -> u8 {
    procs()[slot].personality
}

/// A bridge's Daraja calls (17, 18, 24, 53, 54, 55; 49 to 52 and 56 are in the main table). True if `f.rax` was one.
fn bridge_call(pid: usize, f: &mut TrapFrame) -> bool {
    use crate::foreign as d;
    if let Some(fs) = d::partner(pid) {
        reap(fs);
    }
    match f.rax {
        SYS_CHANNEL_READ => f.rax = res(d::channel_read(pid, f.rdi, f.rsi, f.rdx, f.rcx, f.r8)),
        SYS_CHANNEL_WRITE => {
            f.rax = match d::channel_write(pid, f.rdi, f.rsi, f.rdx, f.rcx, f.r8) {
                Ok(d::Reply::Result(s, v)) => {
                    procs()[s].frame.rax = v;
                    wd_block(s, false);
                    procs()[s].state = State::Runnable;
                    0
                }
                Ok(d::Reply::Exit(s, _)) => {
                    procs()[s].state = State::Dead;
                    reap(s);
                    0
                }
                Err(e) => err(e),
            }
        }
        SYS_WAIT_ONE => match d::wait_one(pid, f.rdi, f.rsi, f.rdx as i64) {
            Ok(d::Wait::Now(s)) => f.rax = s,
            Ok(d::Wait::Block) => {
                procs()[pid].state = State::WaitChan;
                wd_block(pid, true);
                switch(f); // wake_bridge puts the signals in rax
            }
            Err(e) => f.rax = err(e),
        },
        SYS_FPROC_START => {
            f.rax = match d::fproc_start(pid, f.rdi, f.rsi, f.rdx) {
                Ok((s, rip, rsp)) => {
                    start_frame(s, rip, rsp);
                    0
                }
                Err(e) => err(e),
            }
        }
        SYS_FPROC_SET_TLS => {
            f.rax = match d::fproc_set_tls(pid, f.rdi, f.rsi, f.rdx) {
                Ok((s, which, v)) => {
                    if which == 0 {
                        procs()[s].fs_base = v;
                    } else {
                        procs()[s].gs_base = v;
                    }
                    0
                }
                Err(e) => err(e),
            }
        }
        SYS_FPROC_KILL => {
            f.rax = match d::fproc_kill(pid, f.rdi, f.rsi) {
                Ok(s) => {
                    procs()[s].state = State::Dead;
                    reap(s);
                    0
                }
                Err(e) => err(e),
            }
        }
        _ => return false,
    }
    true
}

// FS and GS bases (AFR-0001 7.7). Only foreign processes have their own; a native process runs with both at 0, as
// before. CR4.FSGSBASE is off (cpu.rs syscall_init), so ring 3 cannot change them except by loading a selector, and
// the kernel reads them back from the MSRs whenever a foreign process stops running.
fn tls_save(slot: usize) {
    let p = &mut procs()[slot];
    if p.personality != PERS_NATIVE {
        // SAFETY: architectural MSRs; the kernel itself never uses FS or GS.
        unsafe {
            p.fs_base = crate::cpu::rdmsr(crate::cpu::MSR_FS_BASE);
            p.gs_base = crate::cpu::rdmsr(crate::cpu::MSR_GS_BASE);
        }
    }
}
fn tls_write(fs: u64, gs: u64) {
    // SAFETY: as tls_save; the values are canonical (set by the kernel at spawn, or read back from the MSRs).
    unsafe {
        crate::cpu::wrmsr(crate::cpu::MSR_FS_BASE, fs);
        crate::cpu::wrmsr(crate::cpu::MSR_GS_BASE, gs);
    }
}
/// Before `slot` first runs: its bases if it is foreign. (Every base is 0 when run_all starts.)
fn tls_load(slot: usize) {
    let p = &procs()[slot];
    if p.personality != PERS_NATIVE {
        tls_write(p.fs_base, p.gs_base);
    }
}
/// From `from` to `to`: native to native costs nothing; anything foreign on either side sets `to`'s bases.
fn tls_switch(from: usize, to: usize) {
    // the two personality bytes only (no copy of a whole Proc): native to native stays two compares
    let (pa, pb) = (procs()[from].personality, procs()[to].personality);
    if pb != PERS_NATIVE {
        let b = &procs()[to];
        tls_write(b.fs_base, b.gs_base);
    } else if pa != PERS_NATIVE {
        tls_write(0, 0);
    }
}
/// Back to the kernel: both bases 0 again.
fn tls_clear() {
    tls_write(0, 0);
}
/// The FS and GS bases the CPU holds now (for `daraja selftest`: both 0 outside ring 3).
pub fn tls_now() -> (u64, u64) {
    // SAFETY: reads only.
    unsafe { (crate::cpu::rdmsr(crate::cpu::MSR_FS_BASE), crate::cpu::rdmsr(crate::cpu::MSR_GS_BASE)) }
}

/// A timer interrupt arrived while a process ran in ring 3: its slice is over.
pub fn preempt(f: &mut TrapFrame) {
    if !active() {
        return;
    }
    // Only a tick that interrupted ring 3 may switch or draw: a system call waiting with interrupts open (cell_event,
    // WIN_GETKEY) is kernel code in progress, and the desk's rule is that nothing draws over it (architect, S2).
    if f.cs & 3 != 3 {
        return;
    }
    // SAFETY: single core, trap handler.
    let cur = unsafe { CURRENT };
    free_deferred_kstack(cur);
    if gate_tick(cur, f) {
        return;
    }
    let wd_mon = crate::watchdog::is_monitored(cur);
    let wd_t0 = if wd_mon { wd_now_ms() } else { 0 };
    // SAFETY: as above.
    if unsafe { CELL_PID } == Some(cur) {
        let mut wake_ok = true;
        let mut tick_us = 0u64;
        let mut bg_together = false;
        let other_runnable = procs().iter().enumerate().any(|(i, p)| i != cur && p.state == State::Runnable);
        // the desk keeps drawing while the window's owner computes (at most every 10 ms, the desk's own pace), and
        // "Close anyway" stops it here, as a fault would
        // the serial line's bytes go to the window as Nia's loop poll hands them over: keys, and Ctrl+\ (the close
        // request, then "Close anyway"), even while the owner computes without a call.
        // The desk pass runs with interrupts OPEN, as in mainline, before the process resumes (the architect's S2
        // condition: a full frame in debug took 51 ms, past the 20 ms interrupts may stay masked; pc-cell3 on the cloud runner,
        // 14 Nov). A tick that lands meanwhile interrupted ring 0, so it returns at once (above); the trap's EOI is
        // already sent; nothing else can enter here, and the desk's own stack takes the nesting.
        on_desk(|| {
            let t0 = crate::timer::cycles();
            crate::cpu::sti();
            while let Some(b) = crate::uart::getc() {
                crate::desk::cell_serial_byte(b);
            }
            if !crate::desk::cell_forced() {
                crate::desk::app_tick();
            }
            tick_us = crate::timer::cycles().saturating_sub(t0) * 1_000_000 / crate::timer::hz().max(1);
            bg_together = crate::desk::cell_bg_together();
            if !other_runnable && crate::desk::cell_parked_now() && !crate::desk::cell_forced() {
                let _ = park_vmo_pages(cur);
                crate::desk::app_park_wait();
                wake_ok = wake_vmo_pages(cur).is_ok();
            }
            crate::cpu::cli();
        });
        TICK_MAX_US.fetch_max(tick_us, Ordering::Relaxed);
        set_bg_workload(cur, bg_together);
        if crate::desk::cell_forced() || !wake_ok {
            if !wake_ok {
                crate::kprintln!("[P{}] stopped: out of memory waking PageVault VMOs", cur);
            } else {
                crate::kprintln!("[P{}] stopped: Close anyway (the window's owner did not answer its close request)", cur);
            }
            procs()[cur].state = State::Dead;
            ended(cur);
            switch(f);
            return;
        }
    } else if crate::desk::shown() {
        on_desk(|| {
            crate::cpu::sti();
            crate::desk::background_idle_tick();
            crate::cpu::cli();
        });
    }
    if wd_mon {
        let wd_t1 = wd_now_ms();
        crate::watchdog::credit_kernel_ms(cur, wd_t1.saturating_sub(wd_t0));
        let manual_close = unsafe { CELL_PID } == Some(cur) && crate::desk::cell_close_pending();
        match crate::watchdog::check_slice(cur, wd_t1, manual_close) {
            crate::watchdog::Action::Healthy => {}
            crate::watchdog::Action::Warn { elapsed_ms } => {
                let mut nb = [0u8; 24];
                let n = crate::watchdog::slot_name(cur, &mut nb);
                let nm = core::str::from_utf8(&nb[..n]).unwrap_or("app");
                crate::kprintln!("[watchdog] P{} ({}) not responding ({} ms)", cur, nm, elapsed_ms);
                if unsafe { CELL_PID } == Some(cur) && crate::desk::shown() {
                    on_desk(|| {
                        crate::cpu::sti();
                        crate::desk::set_watchdog_hung(true);
                        crate::desk::notify("App not responding: watchdog monitoring");
                        crate::cpu::cli();
                    });
                }
            }
            crate::watchdog::Action::Kill { elapsed_ms, restart, loop_tripped } => {
                let mut nb = [0u8; 24];
                let n = crate::watchdog::slot_name(cur, &mut nb);
                let nm = core::str::from_utf8(&nb[..n]).unwrap_or("app");
                crate::kprintln!(
                    "[watchdog] P{} ({}) force-closed after {} ms (restart={}, loop_breaker={})",
                    cur, nm, elapsed_ms, restart, loop_tripped
                );
                LAST_WD_RESTART.store(restart, Ordering::Release);
                LAST_WD_LOOP_TRIP.store(loop_tripped, Ordering::Release);
                if unsafe { CELL_PID } == Some(cur) && crate::desk::shown() {
                    on_desk(|| {
                        crate::cpu::sti();
                        crate::desk::set_watchdog_hung(false);
                        if loop_tripped {
                            crate::desk::notify("App restart paused by loop-breaker");
                        } else {
                            crate::desk::notify("Hung app closed automatically");
                        }
                        crate::cpu::cli();
                    });
                }
                procs()[cur].state = State::Dead;
                ended(cur);
                switch(f);
                return;
            }
        }
    }
    // SAFETY: single core, trap handler with interrupts masked.
    if unsafe { HAS_BG_WORKLOAD } {
        let any_fg = procs().iter().any(|p| p.state == State::Runnable && !p.bg_workload);
        // SAFETY: single core, trap handler with interrupts masked.
        unsafe {
            if any_fg {
                SCHED_WINDOW_TICKS += 1;
                if procs()[cur].bg_workload {
                    SCHED_BG_TICKS += 1;
                } else {
                    SCHED_FG_TICKS += 1;
                }
                if SCHED_WINDOW_TICKS >= SCHED_WINDOW {
                    SCHED_WINDOW_TICKS = 0;
                    SCHED_BG_TICKS = 0;
                    SCHED_FG_TICKS = 0;
                }
            } else {
                SCHED_WINDOW_TICKS = 0;
                SCHED_BG_TICKS = 0;
                SCHED_FG_TICKS = 0;
            }
        }
    }
    procs()[cur].slices += 1;
    if next_runnable(cur).is_some_and(|n| n != cur) {
        TIMER_SWITCHES.fetch_add(1, Ordering::Relaxed);
        switch(f); // still Runnable: it goes to the back of the line
    }
}

/// A process faulted: it dies, the others go on.
pub fn fault(f: &mut TrapFrame, vector: u64, addr: u64) {
    // SAFETY: single core, trap handler.
    let pid = unsafe { CURRENT };
    FAULTS.fetch_add(1, Ordering::Relaxed);
    // the tail is the shared log's wording (ARM: "EL0 fault in P.. killing"), which the registry reads
    crate::kprintln!(
        "[P{}] fault: vector {} at RIP {:#x} (address {:#x}); process stopped (EL0 fault in P{}, ring 3: killing it)",
        pid, vector, f.rip, addr, pid
    );
    procs()[pid].state = State::Dead;
    ended(pid);
    let p = procs()[pid].personality;
    if p != PERS_NATIVE {
        if let Some(b) = crate::foreign::ended_by_fault(pid, p, vector, f.error, addr, f.rip, f.rsp) {
            wake_bridge(b);
        }
    }
    switch(f);
}

// ------------------------------------------------------------------- the programs --
global_asm!(
    r#"
// Receiver: holds a RECV capability (handle 0). Marks its own data page, waits for a
// message, then tries what it has no right to do.
.global proc_prog_recv
.global proc_prog_recv_end
proc_prog_recv:
    movabs rcx, {data}
    mov qword ptr [rcx], 0xEC7
    mov eax, 4              // RECV(0): nothing yet -> blocks until the sender sends
    xor edi, edi
    int 0x80
    mov rdi, rax
    mov eax, 1              // print what arrived
    int 0x80
    mov eax, 3              // SEND(0, 0x99): it holds only RECV -> refused
    xor edi, edi
    mov esi, 0x99
    int 0x80
    mov eax, 4              // RECV(2): no capability at that handle at all -> refused
    mov edi, 2
    int 0x80
    movabs rcx, {data}      // its data page: still its own mark, whatever the sender wrote
    mov rdi, [rcx]
    mov eax, 1
    int 0x80
    xor eax, eax            // exit(0)
    xor edi, edi
    int 0x80
proc_prog_recv_end:

// Sender: holds a SEND capability (handle 0). Marks its data page (same address as the
// receiver's), sends 0x42, then tries to receive on its send-only handle.
.global proc_prog_send
.global proc_prog_send_end
proc_prog_send:
    movabs rcx, {data}
    mov qword ptr [rcx], 0x5E4D
    mov eax, 3              // SEND(0, 0x42)
    xor edi, edi
    mov esi, 0x42
    int 0x80
    mov eax, 4              // RECV(0): it holds only SEND -> refused
    xor edi, edi
    int 0x80
    movabs rcx, {data}
    mov rdi, [rcx]
    mov eax, 1
    int 0x80
    xor eax, eax
    xor edi, edi
    int 0x80
proc_prog_send_end:

// Endpoint check (review R1-10): a receiver that waits on handle 0, prints what arrives
// (or the refusal's EPERM) and exits; two senders that each send their own value on
// handle 0. Which endpoint handle 0 names is the capability's business, not the program's.
.global proc_prog_eprecv
.global proc_prog_eprecv_end
proc_prog_eprecv:
    mov eax, 4              // RECV(0)
    xor edi, edi
    int 0x80
    mov rdi, rax
    mov eax, 1              // print what arrived
    int 0x80
    xor eax, eax
    xor edi, edi
    int 0x80
proc_prog_eprecv_end:
.global proc_prog_epsenda
.global proc_prog_epsenda_end
proc_prog_epsenda:
    mov eax, 3              // SEND(0, 0xA1)
    xor edi, edi
    mov esi, 0xA1
    int 0x80
    xor eax, eax
    xor edi, edi
    int 0x80
proc_prog_epsenda_end:
.global proc_prog_epsendb
.global proc_prog_epsendb_end
proc_prog_epsendb:
    mov eax, 3              // SEND(0, 0xB2)
    xor edi, edi
    mov esi, 0xB2
    int 0x80
    xor eax, eax
    xor edi, edi
    int 0x80
proc_prog_epsendb_end:

// Worker: spins until the timer has sliced it 3 times, then prints its count and exits.
// It never yields: only the timer can take the CPU from it.
.global proc_prog_worker
.global proc_prog_worker_end
proc_prog_worker:
2:
    mov eax, 5              // how many times have I been preempted?
    int 0x80
    cmp rax, 3
    jb 2b
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor eax, eax
    xor edi, edi
    int 0x80
proc_prog_worker_end:

// sleep: say it started (0x51), ask the kernel for 300 ms, print what it measured, exit 0
.global proc_prog_sleep
.global proc_prog_sleep_end
proc_prog_sleep:
    mov eax, 1
    mov edi, 0x51
    int 0x80
    mov eax, 15
    mov edi, 300
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor eax, eax
    xor edi, edi
    int 0x80
proc_prog_sleep_end:

// sleep1s: the same, asking for 1000 ms (`sleepgap`, suite pc-sleep-masked: the longest masked stretch of a sleep)
.global proc_prog_sleep1s
.global proc_prog_sleep1s_end
proc_prog_sleep1s:
    mov eax, 15
    mov edi, 1000
    int 0x80
    xor eax, eax
    xor edi, edi
    int 0x80
proc_prog_sleep1s_end:

// gui: the ARM `user_gui` (the `wm` demo) in x86: a 200x100 window whose background
// colour depends on the pid, a gold header bar, a green and a red block, present, exit.
.global proc_prog_gui
.global proc_prog_gui_end
proc_prog_gui:
    mov eax, 8
    int 0x80
    mov r13, rax
    mov eax, 20
    mov edi, 200
    mov esi, 100
    int 0x80
    mov r12, rax
    mov eax, 0x081018
    imul eax, r13d
    add eax, 0x203040
    mov r9d, eax
    mov eax, 21
    mov rdi, r12
    xor esi, esi
    xor edx, edx
    mov ecx, 200
    mov r8d, 100
    int 0x80
    mov eax, 21
    mov rdi, r12
    xor esi, esi
    xor edx, edx
    mov ecx, 200
    mov r8d, 18
    mov r9d, 0xE0A000
    int 0x80
    mov eax, 21
    mov rdi, r12
    mov esi, 14
    mov edx, 30
    mov ecx, 78
    mov r8d, 52
    mov r9d, 0x27C93F
    int 0x80
    mov eax, 21
    mov rdi, r12
    mov esi, 104
    mov edx, 30
    mov ecx, 82
    mov r8d, 52
    mov r9d, 0xFF5F56
    int 0x80
    mov eax, 22
    int 0x80
    xor eax, eax
    xor edi, edi
    int 0x80
proc_prog_gui_end:

// edit: a 210x110 window (dark body, blue header); every key typed is drawn at the cursor
// until '~', then a last present and exit 0. The ARM `user_edit` program, in x86.
.global proc_prog_edit
.global proc_prog_edit_end
proc_prog_edit:
    mov eax, 20
    mov edi, 210
    mov esi, 110
    int 0x80
    mov r12, rax
    mov eax, 21
    mov rdi, r12
    xor esi, esi
    xor edx, edx
    mov ecx, 210
    mov r8d, 110
    mov r9d, 0x141A28
    int 0x80
    mov eax, 21
    mov rdi, r12
    xor esi, esi
    xor edx, edx
    mov ecx, 210
    mov r8d, 18
    mov r9d, 0x1B3A6B
    int 0x80
    mov eax, 22
    int 0x80
    mov r13d, 8
    mov r14d, 28
2:
    mov eax, 24
    int 0x80
    cmp rax, 0x7E
    je 4f
    mov r15, rax
    mov eax, 23
    mov rdi, r12
    mov rsi, r13
    mov rdx, r14
    mov rcx, r15
    mov r8d, 0xE0E6F0
    int 0x80
    add r13, 8
    cmp r13, 200
    jb 3f
    mov r13d, 8
    add r14, 10
3:
    mov eax, 22
    int 0x80
    jmp 2b
4:
    mov eax, 22
    int 0x80
    xor eax, eax
    xor edi, edi
    int 0x80
proc_prog_edit_end:

// vmo: process memory (AFR-0001 7.6, S1). Prints every result with SYS_PRINT, in this order, for pc-vmo's grader:
//  1. a 1 MiB object: its handle (0), its address (MAP_LO); the first and last words read 0 (zeroed); the last
//     word written and read back (0x5eed)
//  2. refusals: map with EXECUTE (E_PERM, -1); size 100 (E_INVAL, -5); 32 MiB more, past the per-process cap
//     (E_NOMEM, -6); map of an empty handle (E_BADHANDLE, -2)
//  3. a 4 KiB object mapped: its address, after the 1 MiB one and its guard page
//  4. a buffer across the 1 MiB object's guard page, handed to a v0 call: refused (EPERM)
//  5. unmap the 1 MiB object (0), again (-5); a 16 MiB object created and mapped: its address (first fit)
//  6. a 4 KiB object created and never mapped (its handle, 2): it keeps its reservation until the process ends;
//     then 4 KiB objects created and mapped until the handle table is full: each address, then -6
//  7. a jump into the 16 MiB object: it is not executable, so the CPU faults and the kernel stops the process
.global proc_prog_vmo
.global proc_prog_vmo_end
proc_prog_vmo:
    mov eax, 32
    mov edi, 0x100000
    int 0x80
    mov r12, rax
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 33
    mov rdi, r12
    xor esi, esi
    mov edx, 0x100000
    mov ecx, 3
    int 0x80
    mov r13, rax
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov rdi, qword ptr [r13]
    mov eax, 1
    int 0x80
    mov rdi, qword ptr [r13 + 0xFFFF8]
    mov eax, 1
    int 0x80
    mov eax, 0x5EED
    mov qword ptr [r13 + 0xFFFF8], rax
    mov rdi, qword ptr [r13 + 0xFFFF8]
    mov eax, 1
    int 0x80
    mov eax, 32
    mov edi, 0x1000
    int 0x80
    mov r14, rax
    mov eax, 33
    mov rdi, r14
    xor esi, esi
    mov edx, 0x1000
    mov ecx, 7
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 32
    mov edi, 100
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 32
    mov edi, 0x2000000
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 33
    mov edi, 7
    xor esi, esi
    mov edx, 0x1000
    mov ecx, 3
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 33
    mov rdi, r14
    xor esi, esi
    mov edx, 0x1000
    mov ecx, 3
    int 0x80
    mov r15, rax
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 14
    lea rdi, [r13 + 0xFFFF0]
    mov esi, 0x20
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 34
    mov rdi, r13
    mov esi, 0x100000
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 34
    mov rdi, r13
    mov esi, 0x100000
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 32
    mov edi, 0x1000000
    int 0x80
    mov rbx, rax
    mov eax, 33
    mov rdi, rbx
    xor esi, esi
    mov edx, 0x1000000
    mov ecx, 3
    int 0x80
    mov rbx, rax
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 32
    mov edi, 0x1000
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
2:
    mov eax, 32
    mov edi, 0x1000
    int 0x80
    test rax, rax
    js 3f
    mov rdi, rax
    mov eax, 33
    xor esi, esi
    mov edx, 0x1000
    mov ecx, 3
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    jmp 2b
3:
    mov rdi, rax
    mov eax, 1
    int 0x80
    jmp rbx
proc_prog_vmo_end:

// uptr (suite pc-userptr, gap G2 on the PC): every call that takes a user address, handed four bad ranges of 16
// bytes: the kernel's canary (its address arrives in rdi from uptr_test), a non-canonical address, a range from the
// top of the caller's own stack past the end of its ring-3 range, and one that wraps from the top of the address
// space round into the kernel's low memory. Handle 0 is a CELL (uptr_test grants it) and the window is opened, so
// CELL_PUT gets past its handle check to the pointer; a 4 KiB object is mapped, so VMO_UNMAP has a live mapping to
// match. Prints with SYS_PRINT: the object's address; cell_open (0); then for each range AI with it as the prompt,
// AI with it as the reply buffer, SPEAK with it as the text (each EPERM), VMO_UNMAP of it (E_INVAL) and CELL_PUT of
// 16 bytes from it (E_FAULT), CELL_PUT_TEXT of 16 bytes from it (E_FAULT) and DNS_A with it as the name (handle 1, a NET grant; E_FAULT), RANDOM_FILL of 16 bytes
// into it (handle 2) and TIME_NOW into it (handle 3), plus TCP_ACCEPT/UDP/VFS/LAN_RA_SEND/LAN_PD_GET (handle 5, LanDhcpRa) (E_FAULT each); then AI with its own read-only code page as the
// reply buffer (EPERM: inside its range, but not writable), RANDOM_FILL, TIME_NOW, TCP_ACCEPT, UDP_RECV_FROM, VFS_STAT, VFS_READ, and LAN_PD_GET into it (E_FAULT: the uaccess
// door refuses a write to a page that is not writable); then, with RFLAGS.DF set by `std`, SPEAK of its own 16-byte text "DF-LOCK-16-BYTES" (0, and
// spoken exactly: the kernel clears DF at entry, isr_common's cld; a regression lock); the object's own unmap (0) and
// 0x5afe. Stack: [rsp] the four ranges, [rsp+32]
// the prompt "hi", [rsp+48] a reply buffer. (CELL_PUT_TEXT only reads its buffer, so its code page is legal: not
// a case here.)
// RULE: a new system call that takes a user address adds its line here, and to scripts/pc-userptr-test.sh, in the
// same commit that adds the call.
.global proc_prog_uptr
.global proc_prog_uptr_end
proc_prog_uptr:
    mov r15, rdi
    sub rsp, 128
    mov word ptr [rsp + 32], 0x6968
    mov qword ptr [rsp], r15
    mov rax, 0x8000000000000000
    mov qword ptr [rsp + 8], rax
    mov rax, 0x000001000003FFF8
    mov qword ptr [rsp + 16], rax
    mov rax, 0xFFFFFFFFFFFFFFF8
    mov qword ptr [rsp + 24], rax
    mov rax, 0x000035000202000a
    mov qword ptr [rsp + 96], rax
    mov eax, 32
    mov edi, 0x1000
    int 0x80
    mov rdi, rax
    mov eax, 33
    xor esi, esi
    mov edx, 0x1000
    mov ecx, 3
    int 0x80
    mov r13, rax
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 64
    xor edi, edi
    mov esi, 1
    mov edx, 1
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor r12d, r12d
proc_prog_uptr_next:
    mov r14, qword ptr [rsp + r12 * 8]
    mov rdi, r14
    mov esi, 16
    lea rdx, [rsp + 48]
    mov ecx, 16
    mov eax, 13
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    lea rdi, [rsp + 32]
    mov esi, 2
    mov rdx, r14
    mov ecx, 16
    mov eax, 13
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov rdi, r14
    mov esi, 16
    mov eax, 14
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov rdi, r14
    mov esi, 0x1000
    mov eax, 34
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor edi, edi
    xor esi, esi
    xor edx, edx
    mov rcx, r14
    mov r8d, 16
    mov eax, 65
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor edi, edi
    xor esi, esi
    xor edx, edx
    mov rcx, r14
    mov r8d, 16
    mov eax, 69
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 1
    mov rsi, r14
    mov edx, 16
    xor ecx, ecx
    mov eax, 76
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 2
    mov rsi, r14
    mov edx, 16
    mov eax, 77
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 3
    mov rsi, r14
    mov eax, 78
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 1
    mov esi, 80
    mov edx, 4
    mov eax, 80
    int 0x80
    mov qword ptr [rsp + 80], rax
    mov rdi, rax
    mov rsi, r14
    xor edx, edx
    mov eax, 81
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov rdi, qword ptr [rsp + 80]
    xor esi, esi
    mov eax, 75
    int 0x80
    mov edi, 1
    mov esi, 53
    mov eax, 82
    int 0x80
    mov qword ptr [rsp + 88], rax
    mov rdi, rax
    mov rsi, r14
    mov edx, 16
    lea rcx, [rsp + 48]
    xor r8d, r8d
    mov eax, 83
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov rdi, qword ptr [rsp + 88]
    lea rsi, [rsp + 48]
    mov edx, 16
    mov rcx, r14
    xor r8d, r8d
    mov eax, 83
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov rdi, qword ptr [rsp + 88]
    mov rsi, r14
    mov edx, 16
    lea rcx, [rsp + 96]
    mov eax, 84
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov rdi, qword ptr [rsp + 88]
    lea rsi, [rsp + 32]
    mov edx, 2
    mov rcx, r14
    mov eax, 84
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov rdi, qword ptr [rsp + 88]
    xor esi, esi
    mov eax, 75
    int 0x80
    mov edi, 4
    mov rsi, r14
    mov edx, 16
    lea rcx, [rsp + 48]
    mov eax, 85
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 4
    lea rsi, [rsp + 32]
    mov edx, 2
    mov rcx, r14
    mov eax, 85
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 4
    mov rsi, r14
    mov edx, 16
    xor ecx, ecx
    lea r8, [rsp + 48]
    mov r9d, 16
    mov eax, 86
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 4
    lea rsi, [rsp + 32]
    mov edx, 2
    xor ecx, ecx
    mov r8, r14
    mov r9d, 16
    mov eax, 86
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 5
    xor esi, esi
    mov rdx, r14
    mov ecx, 16
    mov eax, 87
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 5
    mov rsi, r14
    mov eax, 88
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 6
    mov rsi, r14
    mov edx, 16
    xor ecx, ecx
    lea r8, [rsp + 32]
    mov r9d, 2
    mov eax, 89
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 6
    lea rsi, [rsp + 32]
    mov edx, 2
    xor ecx, ecx
    mov r8, r14
    mov r9d, 16
    mov eax, 89
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 6
    mov rsi, r14
    mov edx, 16
    mov eax, 90
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 6
    mov rsi, r14
    mov edx, 16
    lea rcx, [rsp + 48]
    mov r8d, 16
    mov eax, 91
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 6
    lea rsi, [rsp + 32]
    mov edx, 2
    mov rcx, r14
    mov r8d, 16
    mov eax, 91
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 6
    mov rsi, r14
    mov edx, 16
    mov eax, 92
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 6
    mov rsi, r14
    mov edx, 16
    lea rcx, [rsp + 32]
    mov r8d, 2
    mov eax, 93
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 6
    lea rsi, [rsp + 32]
    mov edx, 2
    mov rcx, r14
    mov r8d, 16
    mov eax, 93
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 1
    mov rsi, r14
    mov edx, 16
    lea rcx, [rsp + 48]
    mov r8d, 16
    xor r9d, r9d
    mov eax, 94
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 1
    lea rsi, [rsp + 32]
    mov edx, 2
    mov rcx, r14
    mov r8d, 16
    xor r9d, r9d
    mov eax, 94
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 7
    mov rsi, r14
    mov edx, 16
    lea rcx, [rsp + 48]
    mov r8d, 16
    mov r9d, 10
    mov eax, 95
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 7
    lea rsi, [rsp + 32]
    mov edx, 12
    mov rcx, r14
    mov r8d, 16
    mov r9d, 10
    mov eax, 95
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 1
    mov rsi, r14
    mov eax, 96
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 4
    mov rsi, r14
    mov eax, 97
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor edi, edi
    mov rsi, r14
    mov edx, 16
    mov eax, 98
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor edi, edi
    mov esi, 1
    mov edx, 0x00020002
    mov rcx, r14
    mov r8d, 16
    mov eax, 99
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    inc r12
    cmp r12, 4
    jb proc_prog_uptr_next
    lea rdi, [rsp + 32]
    mov esi, 2
    mov rdx, 0x0000010000000000
    mov ecx, 16
    mov eax, 13
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 2
    mov rsi, 0x0000010000000000
    mov edx, 16
    mov eax, 77
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 3
    mov rsi, 0x0000010000000000
    mov eax, 78
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 1
    mov esi, 80
    mov edx, 4
    mov eax, 80
    int 0x80
    mov qword ptr [rsp + 80], rax
    mov rdi, rax
    mov rsi, 0x0000010000000000
    xor edx, edx
    mov eax, 81
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov rdi, qword ptr [rsp + 80]
    xor esi, esi
    mov eax, 75
    int 0x80
    mov edi, 1
    mov esi, 53
    mov eax, 82
    int 0x80
    mov qword ptr [rsp + 88], rax
    mov rdi, rax
    mov rsi, 0x0000010000000000
    mov edx, 16
    lea rcx, [rsp + 48]
    xor r8d, r8d
    mov eax, 83
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov rdi, qword ptr [rsp + 88]
    xor esi, esi
    mov eax, 75
    int 0x80
    mov edi, 4
    lea rsi, [rsp + 32]
    mov edx, 2
    mov rcx, 0x0000010000000000
    mov eax, 85
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 4
    lea rsi, [rsp + 32]
    mov edx, 2
    xor ecx, ecx
    mov r8, 0x0000010000000000
    mov r9d, 16
    mov eax, 86
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 5
    mov rsi, 0x0000010000000000
    mov eax, 88
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 6
    lea rsi, [rsp + 32]
    mov edx, 2
    mov rcx, 0x0000010000000000
    mov r8d, 16
    mov eax, 91
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 1
    lea rsi, [rsp + 32]
    mov edx, 2
    mov rcx, 0x0000010000000000
    mov r8d, 16
    xor r9d, r9d
    mov eax, 94
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 7
    lea rsi, [rsp + 32]
    mov edx, 12
    mov rcx, 0x0000010000000000
    mov r8d, 16
    mov r9d, 10
    mov eax, 95
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 1
    mov rsi, 0x0000010000000000
    mov eax, 96
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 4
    mov rsi, 0x0000010000000000
    mov eax, 97
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor edi, edi
    xor esi, esi
    mov edx, 16
    mov eax, 98
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 1
    lea rsi, [rsp + 32]
    mov edx, 16
    mov eax, 98
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 99
    lea rsi, [rsp + 32]
    mov edx, 16
    mov eax, 98
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor edi, edi
    lea rsi, [rsp + 32]
    mov edx, 65540
    mov eax, 98
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor edi, edi
    mov esi, 1
    mov edx, 0x00020002
    xor ecx, ecx
    mov r8d, 16
    mov eax, 99
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 1
    mov esi, 1
    mov edx, 0x00020002
    lea rcx, [rsp + 32]
    mov r8d, 16
    mov eax, 99
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 99
    mov esi, 1
    mov edx, 0x00020002
    lea rcx, [rsp + 32]
    mov r8d, 16
    mov eax, 99
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor edi, edi
    mov esi, 1
    mov edx, 0x00020002
    lea rcx, [rsp + 32]
    mov r8d, 65540
    mov eax, 99
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor edi, edi
    mov esi, 1
    mov edx, 0x00010401
    lea rcx, [rsp + 32]
    mov r8d, 16
    mov eax, 99
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor edi, edi
    mov esi, 1
    mov edx, 0x04010001
    lea rcx, [rsp + 32]
    mov r8d, 16
    mov eax, 99
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov rax, 0x2D4B434F4C2D4644
    mov qword ptr [rsp + 64], rax
    mov rax, 0x53455459422D3631
    mov qword ptr [rsp + 72], rax
    std
    lea rdi, [rsp + 64]
    mov esi, 16
    mov eax, 14
    int 0x80
    cld
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov rdi, r13
    mov esi, 0x1000
    mov eax, 34
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 0x5afe
    mov eax, 1
    int 0x80
    xor eax, eax
    xor edi, edi
    int 0x80
proc_prog_uptr_end:

// acset (suite pc-userptr, the AC test): set RFLAGS.AC from ring 3, then SYS_TEST_RAWREAD; print what came back.
.global proc_prog_acset
.global proc_prog_acset_end
proc_prog_acset:
    pushfq
    or qword ptr [rsp], 0x40000
    popfq
    mov eax, 127
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor eax, eax
    xor edi, edi
    int 0x80
proc_prog_acset_end:

// cell: the cell window (AFR-0001 7.6, S2), handle 0 a CELL. Prints, in order: cell_open (0); a second cell_open
// (E_WOULDBLOCK, the window is held); cell_size (cols << 14 | rows); a put of 4 cells from the data page (4); a put
// from address 0x1000 (E_FAULT); a put of 241 bytes (E_INVAL); a put on row 100 (0, clipped); cell_cursor (0). Then
// every event it gets: a close request (kind 3) makes it exit 7; the key 's' makes it spin with no calls (for Close
// anyway); a closed event (kind 4) or an error makes it exit 9.
.global proc_prog_cell
.global proc_prog_cell_end
proc_prog_cell:
    mov eax, 64
    xor edi, edi
    mov esi, 64
    mov edx, 24
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 64
    xor edi, edi
    mov esi, 64
    mov edx, 24
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 67
    xor edi, edi
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    movabs rcx, {data}
    mov rax, 0x0F440F690F720F41
    mov qword ptr [rcx], rax
    mov eax, 65
    xor edi, edi
    mov esi, 2
    mov edx, 1
    movabs rcx, {data}
    mov r8d, 8
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 65
    xor edi, edi
    xor esi, esi
    xor edx, edx
    mov ecx, 0x1000
    mov r8d, 8
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 65
    xor edi, edi
    xor esi, esi
    xor edx, edx
    movabs rcx, {data}
    mov r8d, 241
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 65
    xor edi, edi
    xor esi, esi
    mov edx, 100
    movabs rcx, {data}
    mov r8d, 8
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 66
    xor edi, edi
    mov esi, 6
    mov edx, 1
    mov ecx, 1
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
2:
    mov eax, 68
    xor edi, edi
    mov rsi, -1
    int 0x80
    mov r12, rax
    mov rdi, rax
    mov eax, 1
    int 0x80
    test r12, r12
    js 4f
    mov rax, r12
    shr rax, 28
    cmp rax, 3
    je 3f
    cmp rax, 4
    je 4f
    cmp r12, 0x10000073
    je 5f
    jmp 2b
3:
    xor eax, eax
    mov edi, 7
    int 0x80
4:
    xor eax, eax
    mov edi, 9
    int 0x80
5:
    jmp 5b
proc_prog_cell_end:

// nocell: no CELL handle (handle 0 is an endpoint): cell_open is refused (E_PERM); it prints that and exits
.global proc_prog_nocell
.global proc_prog_nocell_end
proc_prog_nocell:
    mov eax, 64
    xor edi, edi
    mov esi, 10
    mov edx, 5
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor eax, eax
    xor edi, edi
    int 0x80
proc_prog_nocell_end:

// net3: the network for ring 3 (AFR-0001 7.6, S3), handle 0 a CELL, handle 1 a NET (classes 0, 1, 2). Prints, in
// order: cell_open (0); dials to 224.0.0.1, 0.0.0.1 and 127.0.0.1 (E_PERM each); dns_a of "a..b" (E_INVAL); dns_a of
// "net3.invalid" (E_PEERCLOSED: no checked answer); a dial to 192.168.50.1:18086 (a CONN handle); a second dial
// (E_WOULDBLOCK); the send of GET /index.html (28); recv until it returns 0 (0, then the byte total); tcp_close (0);
// a send on the closed handle (E_BADHANDLE); a dial (a handle) and the send of GET /slow (22); recv with no limit,
// ended by the close request (E_CANCELED); cell_event (the close request, 0x30000000); recv again (E_PEERCLOSED,
// the connection was reset). Exits 7.
.global proc_prog_net3
.global proc_prog_net3_end
proc_prog_net3:
    mov r15, rdi
    mov eax, 64
    xor edi, edi
    mov esi, 40
    mov edx, 10
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 72
    mov edi, 1
    mov esi, 0xE0000001
    mov edx, 80
    mov ecx, 1000
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 72
    mov edi, 1
    mov esi, 0x00000001
    mov edx, 80
    mov ecx, 1000
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 72
    mov edi, 1
    mov esi, 0x7F000001
    mov edx, 80
    mov ecx, 1000
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 76
    mov edi, 1
    lea rsi, [rip + net3_bad]
    mov edx, 4
    mov ecx, 3000
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 76
    mov edi, 1
    lea rsi, [rip + net3_name]
    mov edx, 12
    mov ecx, 6000
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 72
    mov edi, 1
    mov esi, 0xC0A83201
    mov edx, 18086
    mov ecx, 5000
    int 0x80
    mov r13, rax
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 72
    mov edi, 1
    mov esi, 0xC0A83201
    mov edx, 18086
    mov ecx, 5000
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 73
    mov rdi, r13
    lea rsi, [rip + net3_get]
    mov edx, 28
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    // bad pointers on the live connection, before the page is read: the canary, non-canonical, the stack's top
    // running past the ring-3 range, a wrap; send 16 bytes from each, recv up to 32 into each, then recv into its own
    // read-only code page: E_FAULT every time
    mov eax, 73
    mov rdi, r13
    mov rsi, r15
    mov edx, 16
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 73
    mov rdi, r13
    mov rsi, 0x0000800000000000
    mov edx, 16
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 73
    mov rdi, r13
    mov rsi, 0x000001000003FFF8
    mov edx, 16
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 73
    mov rdi, r13
    mov rsi, 0xFFFFFFFFFFFFFFF0
    mov edx, 16
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 74
    mov rdi, r13
    mov rsi, r15
    mov edx, 32
    mov ecx, 1000
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 74
    mov rdi, r13
    mov rsi, 0x0000800000000000
    mov edx, 32
    mov ecx, 1000
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 74
    mov rdi, r13
    mov rsi, 0x000001000003FFF8
    mov edx, 32
    mov ecx, 1000
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 74
    mov rdi, r13
    mov rsi, 0xFFFFFFFFFFFFFFF0
    mov edx, 32
    mov ecx, 1000
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 74
    mov rdi, r13
    mov rsi, 0x0000010000000000
    mov edx, 32
    mov ecx, 1000
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor r14d, r14d
2:
    mov eax, 74
    mov rdi, r13
    movabs rsi, {data}
    mov edx, 4096
    mov ecx, 5000
    int 0x80
    test rax, rax
    jle 3f
    add r14, rax
    jmp 2b
3:
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov rdi, r14
    mov eax, 1
    int 0x80
    mov eax, 75
    mov rdi, r13
    xor esi, esi
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 73
    mov rdi, r13
    lea rsi, [rip + net3_get]
    mov edx, 28
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 72
    mov edi, 1
    mov esi, 0xC0A83201
    mov edx, 18086
    mov ecx, 5000
    int 0x80
    mov r13, rax
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 73
    mov rdi, r13
    lea rsi, [rip + net3_slow]
    mov edx, 22
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 74
    mov rdi, r13
    movabs rsi, {data}
    mov edx, 4096
    mov rcx, -1
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 68
    xor edi, edi
    mov rsi, -1
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 74
    mov rdi, r13
    movabs rsi, {data}
    mov edx, 4096
    xor ecx, ecx
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor eax, eax
    mov edi, 7
    int 0x80
net3_get:
    .ascii "GET /index.html HTTP/1.0\r\n\r\n"
net3_slow:
    .ascii "GET /slow HTTP/1.0\r\n\r\n"
net3_name:
    .ascii "net3.invalid"
net3_bad:
    .ascii "a..b"
proc_prog_net3_end:

// net3b: handle 0 a NET (classes 0, 1, 2), no window. Dials 192.168.50.1:18086 (a handle), sends GET /huge (22),
// reads until a call returns 0 or less: E_TOOBIG past 4 MiB (printed), then the byte total; dials again (a handle:
// the reset freed the route) and sends GET /slow (22); exits 5 with that connection open (the kernel resets it).
.global proc_prog_net3b
.global proc_prog_net3b_end
proc_prog_net3b:
    call 6f
    mov eax, 73
    mov rdi, r13
    lea rsi, [rip + net3b_huge]
    mov edx, 22
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor r14d, r14d
2:
    mov eax, 74
    mov rdi, r13
    movabs rsi, {data}
    mov edx, 4096
    mov ecx, 5000
    int 0x80
    test rax, rax
    jle 3f
    add r14, rax
    jmp 2b
3:
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov rdi, r14
    mov eax, 1
    int 0x80
    call 6f
    mov eax, 73
    mov rdi, r13
    lea rsi, [rip + net3b_slow]
    mov edx, 22
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor eax, eax
    mov edi, 5
    int 0x80
6:
    mov eax, 72
    xor edi, edi
    mov esi, 0xC0A83201
    mov edx, 18086
    mov ecx, 5000
    int 0x80
    mov r13, rax
    mov rdi, rax
    mov eax, 1
    int 0x80
    ret
net3b_huge:
    .ascii "GET /huge HTTP/1.0\r\n\r\n"
net3b_slow:
    .ascii "GET /slow HTTP/1.0\r\n\r\n"
proc_prog_net3b_end:

// wallegress: handle 0 is Grant::NetEgress. Probes 5 endpoints with SYS_TCP_DIAL(72), prints each result,
// closes any opened connection handle with SYS_TCP_CLOSE(75), and exits 0.
.global proc_prog_wallegress
.global proc_prog_wallegress_end
proc_prog_wallegress:
    mov esi, 0x0A000202
    mov edx, 18086
    call 1f
    mov esi, 0x64400101
    mov edx, 80
    call 1f
    mov esi, 0x64400101
    mov edx, 81
    call 1f
    mov esi, 0x5DB8D822
    mov edx, 80
    call 1f
    mov esi, 0x7F000001
    mov edx, 80
    call 1f
    xor eax, eax
    xor edi, edi
    int 0x80
1:
    mov eax, 72
    xor edi, edi
    mov ecx, 2000
    int 0x80
    mov r13, rax
    mov rdi, rax
    mov eax, 1
    int 0x80
    test r13, r13
    js 2f
    mov eax, 75
    mov rdi, r13
    xor esi, esi
    int 0x80
2:
    ret
proc_prog_wallegress_end:

// s3multi (afrinet hosttest, SC-10b-net): handle 0 is Grant::NetMulti. rdi = peer_ip (u32 BE-as-host),
// rsi = peer_port. Opens 4 simultaneous TCP sockets via SYS_TCP_DIAL(72), sends GET on all 4,
// receives HTTP 200 replies in reverse handle order, closes all 4, prints match count (4), and exits 0.
.global proc_prog_s3multi
.global proc_prog_s3multi_end
proc_prog_s3multi:
    mov r12, rdi
    mov r13, rsi
    sub rsp, 64
    lea rsi, [rip + proc_s3multi_req]
    movabs rdi, {data}
    mov ecx, 19
    rep movsb
    xor ebx, ebx
6:
    mov eax, 72
    xor edi, edi
    mov rsi, r12
    mov rdx, r13
    mov ecx, 8000
    int 0x80
    test rax, rax
    js 9f
    mov qword ptr [rsp + rbx * 8], rax
    inc ebx
    cmp ebx, 4
    jl 6b
    xor ebx, ebx
7:
    mov eax, 73
    mov rdi, qword ptr [rsp + rbx * 8]
    movabs rsi, {data}
    mov edx, 19
    int 0x80
    cmp rax, 19
    jne 9f
    inc ebx
    cmp ebx, 4
    jl 7b
    xor r14d, r14d
    mov ebx, 3
8:
    mov eax, 74
    mov rdi, qword ptr [rsp + rbx * 8]
    movabs rsi, {data}
    add rsi, 64
    mov edx, 256
    mov ecx, 8000
    int 0x80
    cmp rax, 12
    jl 81f
    movabs rdi, {data}
    add rdi, 64
    cmp byte ptr [rdi + 9], 0x32
    jne 81f
    cmp byte ptr [rdi + 10], 0x30
    jne 81f
    inc r14d
81:
    dec ebx
    jns 8b
    xor ebx, ebx
82:
    mov eax, 75
    mov rdi, qword ptr [rsp + rbx * 8]
    xor esi, esi
    int 0x80
    inc ebx
    cmp ebx, 4
    jl 82b
    mov rdi, r14
    mov eax, 1
    int 0x80
    add rsp, 64
    xor eax, eax
    xor edi, edi
    cmp r14d, 4
    je 83f
    mov edi, 1
83:
    int 0x80
9:
    add rsp, 64
    xor eax, eax
    mov edi, 1
    int 0x80
proc_s3multi_req:
    .ascii "GET /m HTTP/1.0\r\n\r\n"
proc_prog_s3multi_end:

// rt3 (suite pc-rt3, AFR-0001 7.6 calls 77 and 78): handle 0 a RANDOM, 1 a TIME, 2 a NET (the wrong kind). Prints:
// random_fill of 32 bytes (0) and the buffer's first 8 bytes (first filled with 0xAA, so an untouched buffer shows),
// the same again; random_fill with len 0 and 257 (E_INVAL), on the NET handle (E_PERM), on an empty slot 5
// (E_BADHANDLE), into its own read-only code page (E_FAULT); time_now (0), its seconds and its flags; time_now into the
// code page (E_FAULT) and on the NET handle (E_PERM). With no strong source each random_fill reaching the source is
// E_NOSOURCE (-12) and the buffer stays 0xAA.
.global proc_prog_rt3
.global proc_prog_rt3_end
proc_prog_rt3:
    sub rsp, 128
    mov rax, 0xAAAAAAAAAAAAAAAA
    mov qword ptr [rsp], rax
    mov qword ptr [rsp + 32], rax
    xor edi, edi
    lea rsi, [rsp]
    mov edx, 32
    mov eax, 77
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov rdi, qword ptr [rsp]
    mov eax, 1
    int 0x80
    xor edi, edi
    lea rsi, [rsp + 32]
    mov edx, 32
    mov eax, 77
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov rdi, qword ptr [rsp + 32]
    mov eax, 1
    int 0x80
    xor edi, edi
    lea rsi, [rsp + 64]
    xor edx, edx
    mov eax, 77
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor edi, edi
    lea rsi, [rsp + 64]
    mov edx, 257
    mov eax, 77
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 2
    lea rsi, [rsp + 64]
    mov edx, 16
    mov eax, 77
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 5
    lea rsi, [rsp + 64]
    mov edx, 16
    mov eax, 77
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor edi, edi
    mov rsi, 0x0000010000000000
    mov edx, 16
    mov eax, 77
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 1
    lea rsi, [rsp + 96]
    mov eax, 78
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov rdi, qword ptr [rsp + 96]
    mov eax, 1
    int 0x80
    mov edi, dword ptr [rsp + 108]
    mov eax, 1
    int 0x80
    mov edi, 1
    mov rsi, 0x0000010000000000
    mov eax, 78
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov edi, 2
    lea rsi, [rsp + 96]
    mov eax, 78
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor eax, eax
    xor edi, edi
    int 0x80
proc_prog_rt3_end:


// text3 (suite pc-text3, AFR-0001 7.6 call 69 cell_put_text): handle 0 a CELL. Prints cell_open (0), cell_size, then
// each call's answer in order: rows of Yoruba (8 cells), Hausa (9), Ge'ez (7), Devanagari (7), CJK (8, all wide), a
// ZWJ family and a toned thumb (4), a 41-byte cluster then x (2, the first the box); the malformed buffers (nruns 0,
// runs short of the text, a run boundary inside a code point, 1,025 bytes, address 0x1000, nruns 65); a wide cell
// a wide cell cut by cell_put (2, then 1); a row's pool filled to 1,024 bytes exactly (56, then 4 with the last the
// box); a wide pair at the row's end (2); roles across a cluster (2); invalid UTF-8 (3); wide at cols-2 then zero-write
// wide at cols-1 (2, 0); col=0x1_0000_0000 (E_INVAL). Each buffer is copied from this code to the data page first.
// Then events: a close request (kind 3) exits 7; a closed event or an error exits 9.
.global proc_prog_text3
.global proc_prog_text3_end
proc_prog_text3:
    mov eax, 64
    xor edi, edi
    mov esi, 64
    mov edx, 24
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 67
    xor edi, edi
    int 0x80
    mov r13, rax
    mov rdi, rax
    mov eax, 1
    int 0x80
    shr r13, 14
    sub r13, 3
    lea rsi, [rip + proc_text3_b0]
    movabs rdi, {data}
    mov ecx, 29
    rep movsb
    mov eax, 69
    xor edi, edi
    xor esi, esi
    mov edx, 1
    movabs rcx, {data}
    mov r8d, 29
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    lea rsi, [rip + proc_text3_b1]
    movabs rdi, {data}
    mov ecx, 17
    rep movsb
    mov eax, 69
    xor edi, edi
    xor esi, esi
    mov edx, 2
    movabs rcx, {data}
    mov r8d, 17
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    lea rsi, [rip + proc_text3_b2]
    movabs rdi, {data}
    mov ecx, 25
    rep movsb
    mov eax, 69
    xor edi, edi
    xor esi, esi
    mov edx, 3
    movabs rcx, {data}
    mov r8d, 25
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    lea rsi, [rip + proc_text3_b3]
    movabs rdi, {data}
    mov ecx, 49
    rep movsb
    mov eax, 69
    xor edi, edi
    xor esi, esi
    mov edx, 4
    movabs rcx, {data}
    mov r8d, 49
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    lea rsi, [rip + proc_text3_b4]
    movabs rdi, {data}
    mov ecx, 18
    rep movsb
    mov eax, 69
    xor edi, edi
    xor esi, esi
    mov edx, 5
    movabs rcx, {data}
    mov r8d, 18
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    lea rsi, [rip + proc_text3_b5]
    movabs rdi, {data}
    mov ecx, 32
    rep movsb
    mov eax, 69
    xor edi, edi
    xor esi, esi
    mov edx, 6
    movabs rcx, {data}
    mov r8d, 32
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    lea rsi, [rip + proc_text3_b6]
    movabs rdi, {data}
    mov ecx, 48
    rep movsb
    mov eax, 69
    xor edi, edi
    xor esi, esi
    mov edx, 7
    movabs rcx, {data}
    mov r8d, 48
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    lea rsi, [rip + proc_text3_b7]
    movabs rdi, {data}
    mov ecx, 4
    rep movsb
    mov eax, 69
    xor edi, edi
    xor esi, esi
    mov edx, 12
    movabs rcx, {data}
    mov r8d, 4
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    lea rsi, [rip + proc_text3_b8]
    movabs rdi, {data}
    mov ecx, 8
    rep movsb
    mov eax, 69
    xor edi, edi
    xor esi, esi
    mov edx, 12
    movabs rcx, {data}
    mov r8d, 8
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    lea rsi, [rip + proc_text3_b9]
    movabs rdi, {data}
    mov ecx, 12
    rep movsb
    mov eax, 69
    xor edi, edi
    xor esi, esi
    mov edx, 12
    movabs rcx, {data}
    mov r8d, 12
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 69
    xor edi, edi
    xor esi, esi
    mov edx, 12
    movabs rcx, {data}
    mov r8d, 1025
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 69
    xor edi, edi
    xor esi, esi
    mov edx, 12
    mov ecx, 0x1000
    mov r8d, 8
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    lea rsi, [rip + proc_text3_b12]
    movabs rdi, {data}
    mov ecx, 262
    rep movsb
    mov eax, 69
    xor edi, edi
    xor esi, esi
    mov edx, 12
    movabs rcx, {data}
    mov r8d, 262
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    lea rsi, [rip + proc_text3_b13]
    movabs rdi, {data}
    mov ecx, 9
    rep movsb
    mov eax, 69
    xor edi, edi
    xor esi, esi
    mov edx, 8
    movabs rcx, {data}
    mov r8d, 9
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    lea rsi, [rip + proc_text3_b14]
    movabs rdi, {data}
    mov ecx, 2
    rep movsb
    mov eax, 65
    xor edi, edi
    mov esi, 1
    mov edx, 8
    movabs rcx, {data}
    mov r8d, 2
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    lea rsi, [rip + proc_text3_b15]
    movabs rdi, {data}
    mov ecx, 1014
    rep movsb
    mov eax, 69
    xor edi, edi
    xor esi, esi
    mov edx, 9
    movabs rcx, {data}
    mov r8d, 1014
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    lea rsi, [rip + proc_text3_b16]
    movabs rdi, {data}
    mov ecx, 24
    rep movsb
    mov eax, 69
    xor edi, edi
    mov esi, 56
    mov edx, 9
    movabs rcx, {data}
    mov r8d, 24
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    lea rsi, [rip + proc_text3_b17]
    movabs rdi, {data}
    mov ecx, 12
    rep movsb
    mov eax, 69
    xor edi, edi
    mov rsi, r13
    mov edx, 10
    movabs rcx, {data}
    mov r8d, 12
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    lea rsi, [rip + proc_text3_b18]
    movabs rdi, {data}
    mov ecx, 18
    rep movsb
    mov eax, 69
    xor edi, edi
    xor esi, esi
    mov edx, 11
    movabs rcx, {data}
    mov r8d, 18
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    lea rsi, [rip + proc_text3_b19]
    movabs rdi, {data}
    mov ecx, 10
    rep movsb
    mov eax, 69
    xor edi, edi
    xor esi, esi
    mov edx, 13
    movabs rcx, {data}
    mov r8d, 10
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    lea rsi, [rip + proc_text3_b20]
    movabs rdi, {data}
    mov ecx, 9
    rep movsb
    mov eax, 69
    xor edi, edi
    lea rsi, [r13 + 1]
    mov edx, 10
    movabs rcx, {data}
    mov r8d, 9
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 69
    xor edi, edi
    lea rsi, [r13 + 2]
    mov edx, 10
    movabs rcx, {data}
    mov r8d, 9
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov eax, 69
    xor edi, edi
    movabs rsi, 0x100000000
    mov edx, 10
    movabs rcx, {data}
    mov r8d, 9
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
2:
    mov eax, 68
    xor edi, edi
    mov rsi, -1
    int 0x80
    mov r12, rax
    mov rdi, rax
    mov eax, 1
    int 0x80
    test r12, r12
    js 4f
    mov rax, r12
    shr rax, 28
    cmp rax, 3
    je 3f
    cmp rax, 4
    je 4f
    jmp 2b
3:
    xor eax, eax
    mov edi, 7
    int 0x80
4:
    xor eax, eax
    mov edi, 9
    int 0x80
proc_text3_b0: // yoruba
    .byte 0x02, 0x00, 0x06, 0x00, 0x0e, 0x00, 0x0d, 0x00, 0x0f, 0x00, 0xe1, 0xba, 0xb8, 0xcc, 0x80, 0x20, 0xe1, 0xbb, 0x8d, 0x6d, 0xe1, 0xbb, 0x8d, 0xcc, 0x81, 0x20, 0x64, 0xc3, 0xa9
proc_text3_b1: // hausa
    .byte 0x01, 0x00, 0x0b, 0x00, 0x0f, 0x00, 0xc6, 0x99, 0x61, 0x73, 0x61, 0x20, 0xc9, 0x97, 0x61, 0x79, 0x61
proc_text3_b2: // geez
    .byte 0x01, 0x00, 0x13, 0x00, 0x0f, 0x00, 0xe1, 0x88, 0xb0, 0xe1, 0x88, 0x8b, 0xe1, 0x88, 0x9d, 0x20, 0xe1, 0x88, 0x88, 0xe1, 0x8a, 0xa9, 0xe1, 0x88, 0x89
proc_text3_b3: // devanagari
    .byte 0x01, 0x00, 0x2b, 0x00, 0x0f, 0x00, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa4, 0xa4, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb0, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0xaf, 0x20, 0xe0, 0xa4, 0xa8, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xb8, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xa4, 0xe0, 0xa5, 0x87
proc_text3_b4: // cjk
    .byte 0x01, 0x00, 0x0c, 0x00, 0x0f, 0x00, 0xe4, 0xbd, 0xa0, 0xe5, 0xa5, 0xbd, 0xe4, 0xb8, 0x96, 0xe7, 0x95, 0x8c
proc_text3_b5: // emoji
    .byte 0x01, 0x00, 0x1a, 0x00, 0x0f, 0x00, 0xf0, 0x9f, 0x91, 0xa8, 0xe2, 0x80, 0x8d, 0xf0, 0x9f, 0x91, 0xa9, 0xe2, 0x80, 0x8d, 0xf0, 0x9f, 0x91, 0xa7, 0xf0, 0x9f, 0x91, 0x8d, 0xf0, 0x9f, 0x8f, 0xbd
proc_text3_b6: // long
    .byte 0x01, 0x00, 0x2a, 0x00, 0x0f, 0x00, 0x65, 0xcc, 0x81, 0xcc, 0x81, 0xcc, 0x81, 0xcc, 0x81, 0xcc, 0x81, 0xcc, 0x81, 0xcc, 0x81, 0xcc, 0x81, 0xcc, 0x81, 0xcc, 0x81, 0xcc, 0x81, 0xcc, 0x81, 0xcc, 0x81, 0xcc, 0x81, 0xcc, 0x81, 0xcc, 0x81, 0xcc, 0x81, 0xcc, 0x81, 0xcc, 0x81, 0xcc, 0x81, 0x78
proc_text3_b7: // nruns0
    .byte 0x00, 0x00, 0x61, 0x62
proc_text3_b8: // short
    .byte 0x01, 0x00, 0x03, 0x00, 0x0f, 0x00, 0x61, 0x62
proc_text3_b9: // midcp
    .byte 0x02, 0x00, 0x01, 0x00, 0x0f, 0x00, 0x01, 0x00, 0x0f, 0x00, 0xc3, 0xa9
proc_text3_b12: // nruns65
    .byte 0x41, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00
proc_text3_b13: // wide
    .byte 0x01, 0x00, 0x03, 0x00, 0x0f, 0x00, 0xe4, 0xbd, 0xa0
proc_text3_b14: // cut
    .byte 0x78, 0x0f
proc_text3_b15: // poolA
    .byte 0x01, 0x00, 0xf0, 0x03, 0x0f, 0x00, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xae, 0xe0, 0xa4, 0xbf
proc_text3_b16: // poolB
    .byte 0x01, 0x00, 0x12, 0x00, 0x0f, 0x00, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb7, 0xe0, 0xa4, 0xbf, 0xc3, 0xa9, 0xc3, 0xa9, 0xc3, 0xa9
proc_text3_b17: // rowend
    .byte 0x01, 0x00, 0x06, 0x00, 0x0f, 0x00, 0xe4, 0xbd, 0xa0, 0xe5, 0xa5, 0xbd
proc_text3_b18: // roles
    .byte 0x03, 0x00, 0x01, 0x00, 0x0c, 0x00, 0x02, 0x00, 0x0d, 0x00, 0x01, 0x00, 0x0e, 0x00, 0x65, 0xcc, 0x80, 0x21
proc_text3_b19: // badutf8: 0xFF 0xE1 0xBA a
    .byte 0x01, 0x00, 0x04, 0x00, 0x0f, 0x00, 0xff, 0xe1, 0xba, 0x61
proc_text3_b20: // wide1: 好
    .byte 0x01, 0x00, 0x03, 0x00, 0x0f, 0x00, 0xe5, 0xa5, 0xbd
proc_prog_text3_end:

// fault: write to address 0, a kernel-only page, so the CPU raises a page fault from ring 3
.global proc_prog_fault
.global proc_prog_fault_end
proc_prog_fault:
    xor eax, eax
    mov qword ptr [rax], rax
2:
    jmp 2b
proc_prog_fault_end:

// rt79 (suite pc-rt79, call 79 clock_monotonic; CLOCK_PLAN 4). No handles. Prints, in order: how many of 10,000
// back-to-back calls returned less than the call before (0); how many were not a whole number of microseconds (0);
// the backwards count again after four more calls, each after a 50 ms SYS_SLEEP (0); the difference in ns of two
// calls around a 100 ms SYS_SLEEP; the last value. Exits 0.
.global proc_prog_rt79
.global proc_prog_rt79_end
proc_prog_rt79:
    sub rsp, 16
    xor r12d, r12d
    xor r13d, r13d
    xor r14d, r14d
    mov r15d, 10000
rt79_loop:
    mov eax, 79
    int 0x80
    cmp rax, r12
    jae rt79_fwd1
    inc r13
rt79_fwd1:
    mov r12, rax
    xor edx, edx
    mov ecx, 1000
    div rcx
    test rdx, rdx
    jz rt79_us1
    inc r14
rt79_us1:
    dec r15
    jnz rt79_loop
    mov rdi, r13
    mov eax, 1
    int 0x80
    mov rdi, r14
    mov eax, 1
    int 0x80
    mov r15d, 4
rt79_tick:
    mov edi, 50
    mov eax, 15
    int 0x80
    mov eax, 79
    int 0x80
    cmp rax, r12
    jae rt79_fwd2
    inc r13
rt79_fwd2:
    mov r12, rax
    dec r15
    jnz rt79_tick
    mov rdi, r13
    mov eax, 1
    int 0x80
    mov eax, 79
    int 0x80
    mov qword ptr [rsp], rax
    mov edi, 100
    mov eax, 15
    int 0x80
    mov eax, 79
    int 0x80
    mov r12, rax
    sub rax, qword ptr [rsp]
    mov rdi, rax
    mov eax, 1
    int 0x80
    mov rdi, r12
    mov eax, 1
    int 0x80
    add rsp, 16
    xor eax, eax
    xor edi, edi
    int 0x80
proc_prog_rt79_end:

// zl_spin: rdi = target slice count; spins in ring 3 until SYS_PREEMPTED >= rdi, prints slices, exits 0.
.global proc_prog_zl_spin
.global proc_prog_zl_spin_end
proc_prog_zl_spin:
    mov r12, rdi
1:
    mov ecx, 256
2:
    pause
    dec ecx
    jnz 2b
    mov eax, 5
    int 0x80
    cmp rax, r12
    jb 1b
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor edi, edi
    xor eax, eax
    int 0x80
proc_prog_zl_spin_end:

// zl_recv: blocks immediately on SYS_RECV(0), prints value, exits 0.
.global proc_prog_zl_recv
.global proc_prog_zl_recv_end
proc_prog_zl_recv:
    xor edi, edi
    mov eax, 4
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor edi, edi
    xor eax, eax
    int 0x80
proc_prog_zl_recv_end:

// zl_send: runs 5 slices, then sends 0x42 on endpoint 0, exits 0.
.global proc_prog_zl_send
.global proc_prog_zl_send_end
proc_prog_zl_send:
1:
    mov ecx, 256
2:
    pause
    dec ecx
    jnz 2b
    mov eax, 5
    int 0x80
    cmp rax, 5
    jb 1b
    xor edi, edi
    mov esi, 0x42
    mov eax, 3
    int 0x80
    xor edi, edi
    xor eax, eax
    int 0x80
proc_prog_zl_send_end:

// zl_vmo: creates a 1-page VMO, maps RW, writes/verifies 0x5EED, unmaps, exits 0.
.global proc_prog_zl_vmo
.global proc_prog_zl_vmo_end
proc_prog_zl_vmo:
    mov eax, 32
    mov edi, 0x1000
    int 0x80
    mov rdi, rax
    xor esi, esi
    mov edx, 0x1000
    mov ecx, 3
    mov eax, 33
    int 0x80
    mov r13, rax
    mov qword ptr [r13], 0x5EED
    mov rdi, r13
    mov esi, 0x1000
    mov eax, 34
    int 0x80
    xor edi, edi
    xor eax, eax
    int 0x80
proc_prog_zl_vmo_end:

.global proc_prog_smp_worker
.global proc_prog_smp_worker_end
proc_prog_smp_worker:
    mov r12d, 4
1:
    mov ecx, 50000
    xor eax, eax
2:
    add rax, rcx
    dec ecx
    jnz 2b
    mov eax, 100
    int 0x80
    mov eax, 101
    int 0x80
    dec r12d
    jnz 1b
    mov eax, 8
    int 0x80
    mov rdi, rax
    mov eax, 1
    int 0x80
    xor edi, edi
    xor eax, eax
    int 0x80
proc_prog_smp_worker_end:

.global proc_prog_wd_sleeper
.global proc_prog_wd_sleeper_end
proc_prog_wd_sleeper:
    xor edi, edi
    mov esi, 40
    mov edx, 12
    mov eax, 64
    int 0x80
    mov edi, 350
    mov eax, 15
    int 0x80
    mov edi, 350
    mov eax, 15
    int 0x80
    mov eax, 100
    int 0x80
    mov eax, 101
    int 0x80
    xor edi, edi
    xor eax, eax
    int 0x80
proc_prog_wd_sleeper_end:

.global proc_prog_wd_hang
.global proc_prog_wd_hang_end
proc_prog_wd_hang:
    xor edi, edi
    mov esi, 40
    mov edx, 12
    mov eax, 64
    int 0x80
    mov edi, 16384
    mov eax, 32
    int 0x80
    mov rdi, rax
    xor esi, esi
    mov edx, 16384
    mov ecx, 3
    mov eax, 33
    int 0x80
    cmp rax, 0x1000
    jb 3f
    mov edi, 0xDEADBEEF
    mov qword ptr [rax], rdi
3:
    pause
    jmp 3b
proc_prog_wd_hang_end:
"#,
    data = const DATA_VA,
);

extern "C" {
    static proc_prog_recv: u8;
    static proc_prog_recv_end: u8;
    static proc_prog_send: u8;
    static proc_prog_send_end: u8;
    static proc_prog_eprecv: u8;
    static proc_prog_eprecv_end: u8;
    static proc_prog_epsenda: u8;
    static proc_prog_epsenda_end: u8;
    static proc_prog_epsendb: u8;
    static proc_prog_epsendb_end: u8;
    static proc_prog_worker: u8;
    static proc_prog_worker_end: u8;
    static proc_prog_sleep: u8;
    static proc_prog_sleep_end: u8;
    static proc_prog_sleep1s: u8;
    static proc_prog_sleep1s_end: u8;
    static proc_prog_gui: u8;
    static proc_prog_gui_end: u8;
    static proc_prog_edit: u8;
    static proc_prog_edit_end: u8;
    static proc_prog_fault: u8;
    static proc_prog_fault_end: u8;
    static proc_prog_rt79: u8;
    static proc_prog_rt79_end: u8;
    static proc_prog_vmo: u8;
    static proc_prog_vmo_end: u8;
    static proc_prog_uptr: u8;
    static proc_prog_uptr_end: u8;
    static proc_prog_acset: u8;
    static proc_prog_acset_end: u8;
    static proc_prog_cell: u8;
    static proc_prog_cell_end: u8;
    static proc_prog_nocell: u8;
    static proc_prog_nocell_end: u8;
    static proc_prog_net3: u8;
    static proc_prog_net3_end: u8;
    static proc_prog_net3b: u8;
    static proc_prog_net3b_end: u8;
    static proc_prog_wallegress: u8;
    static proc_prog_wallegress_end: u8;
    static proc_prog_s3multi: u8;
    static proc_prog_s3multi_end: u8;
    static proc_prog_rt3: u8;
    static proc_prog_rt3_end: u8;
    static proc_prog_text3: u8;
    static proc_prog_text3_end: u8;
    static proc_prog_zl_spin: u8;
    static proc_prog_zl_spin_end: u8;
    static proc_prog_zl_recv: u8;
    static proc_prog_zl_recv_end: u8;
    static proc_prog_zl_send: u8;
    static proc_prog_zl_send_end: u8;
    static proc_prog_zl_vmo: u8;
    static proc_prog_zl_vmo_end: u8;
    static proc_prog_smp_worker: u8;
    static proc_prog_smp_worker_end: u8;
    static proc_prog_wd_sleeper: u8;
    static proc_prog_wd_sleeper_end: u8;
    static proc_prog_wd_hang: u8;
    static proc_prog_wd_hang_end: u8;
}

pub enum Prog {
    Recv,
    Send,
    /// RECV on handle 0, print it, exit (the endpoint check)
    EpRecv,
    /// SEND 0xA1 / 0xB2 on handle 0, exit (the endpoint check)
    EpSendA,
    EpSendB,
    Worker,
    Sleep,
    /// SYS_SLEEP for 1000 ms, then exit (the `sleepgap` command, suite pc-sleep-masked)
    Sleep1s,
    Edit,
    Fault,
    /// call 79 clock_monotonic (the `rt79test` command, suite pc-rt79)
    Rt79,
    /// process memory, AFR-0001 7.6 (the `vmotest` command, suite pc-vmo)
    Vmo,
    /// every pointer-taking call handed kernel and bad addresses (the `uptrtest` command, suite pc-userptr)
    Uptr,
    /// sets RFLAGS.AC, then SYS_TEST_RAWREAD (the `actest` command, suite pc-userptr)
    AcSet,
    /// the cell window for ring 3, AFR-0001 7.6 S2 (the `celltest3` command, suite pc-cell3)
    Cell,
    /// a program with no CELL handle calling cell_open
    NoCell,
    /// the network for ring 3, AFR-0001 7.6 S3 (the `nettest3` command, suite pc-net3): CELL and NET handles
    Net3,
    /// the same, NET only: the 4 MiB cap, and an exit with the connection open
    Net3b,
    /// random_fill and time_now, AFR-0001 7.6 calls 77 and 78 (the `rt3test` command, suite pc-rt3)
    Rt3,
    /// cell_put_text, AFR-0001 7.6 call 69 (the `texttest3` command, suite pc-text3)
    Text3,
    /// the `wm` demo window (ARM user_gui)
    Gui,
    /// userland/rustapp built for x86-64 (scripts/build-userapp.sh): compiled Rust in ring 3
    RustApp,
    /// userland/niavm built for x86-64: the Nia WASM interpreter as a ring-3 process
    NiaVm,
    /// niavm's test build (feature sandbox-test, OS_REQUESTS item 9), test images only
    #[cfg(feature = "test-apps")]
    NiaVmSandbox,
    /// userland/afri-httpd built for x86-64 (scripts/build-afrihost.sh): HTTP/1.1 + ACME HTTP-01 daemon
    AfriHttpd,
    /// userland/afri-dns built for x86-64 (scripts/build-afrihost.sh): authoritative-only DNS daemon
    AfriDns,
    /// userland/afri-dhcpd built for x86-64 (scripts/build-afrispot.sh): LAN/VLAN DHCPv4 + SLAAC RA daemon
    AfriDhcpd,
    /// userland/afri-relay built for x86-64 (scripts/build-afrihost.sh): AFR-0012 Edge Relay / Private Server Connector
    AfriRelay,
    /// userland/afri-mail built for x86-64 (scripts/build-afrihost.sh): AfriHost SC-8c Sovereign Mail
    AfriMail,
    /// userland/afri-sync built for x86-64 (scripts/build-afrihost.sh): SC-3 AFR-0014 AfriSync Storage Replication
    AfriSync,
    /// userland/afri-pair built for x86-64 (scripts/build-afrihost.sh): AFR-0013 AfriCloud Pairing Daemon
    AfriPair,
    /// userland/afri-ai-cluster built for x86-64 (scripts/build-afrihost.sh): SC-5 AfriCloud AI Job Router
    AfriAiCluster,
    /// ring-3 EgressPolicy verification probe (afriwall egresstest, suite pc-afriwall)
    WallEgress,
    /// ring-3 4-socket simultaneous S3 muxer probe (afrinet hosttest, suite pc-afrinet-scale)
    S3Multi,
    /// Zero-Lag ZL-1/ZL-3/ZL-4 test programs (suite pc-zerolag)
    ZlSpin,
    ZlRecv,
    ZlSend,
    ZlVmo,
    /// Multi-core & cooperative yield worker (`smpstress`)
    SmpWorker,
    /// Watchdog sleeper (0 false positives, `watchdogtest`)
    WdSleeper,
    /// Watchdog hang + VMO cleanup fixture (`watchdogtest`)
    WdHang,
}

/// The compiled-Rust ring-3 app: the ARM kernel's `rustapp` source, built for x86-64 and
/// linked at USER_BASE (userland/rustapp/linker-x86_64.ld), raw binary from llvm-objcopy.
static RUSTAPP: &[u8] = include_bytes!("rustapp-x86_64.bin");
/// The Nia WASM interpreter (userland/niavm) built for x86-64, same way as RUSTAPP.
static NIAVM: &[u8] = include_bytes!("niavm-x86_64.bin");
#[cfg(feature = "test-apps")]
static NIAVM_SANDBOX: &[u8] = include_bytes!("niavm-sandbox-x86_64.bin");
static AFRI_HTTPD: &[u8] = include_bytes!("afri-httpd-x86_64.bin");
static AFRI_DNS: &[u8] = include_bytes!("afri-dns-x86_64.bin");
static AFRI_DHCPD: &[u8] = include_bytes!("afri-dhcpd-x86_64.bin");
static AFRI_RELAY: &[u8] = include_bytes!("afri-relay-x86_64.bin");
static AFRI_MAIL: &[u8] = include_bytes!("afri-mail-x86_64.bin");
static AFRI_SYNC: &[u8] = include_bytes!("afri-sync-x86_64.bin");
static AFRI_PAIR: &[u8] = include_bytes!("afri-pair-x86_64.bin");
static AFRI_AI_CLUSTER: &[u8] = include_bytes!("afri-ai-cluster-x86_64.bin");

/// The code the last process passed to SYS_EXIT (so `niavm` reports the real one, not an assumed 0).
pub static LAST_EXIT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub fn code(p: Prog) -> &'static [u8] {
    if let Prog::RustApp = p {
        return RUSTAPP;
    }
    if let Prog::NiaVm = p {
        return NIAVM;
    }
    #[cfg(feature = "test-apps")]
    if let Prog::NiaVmSandbox = p {
        return NIAVM_SANDBOX;
    }
    if let Prog::AfriHttpd = p {
        return AFRI_HTTPD;
    }
    if let Prog::AfriDns = p {
        return AFRI_DNS;
    }
    if let Prog::AfriDhcpd = p {
        return AFRI_DHCPD;
    }
    if let Prog::AfriRelay = p {
        return AFRI_RELAY;
    }
    if let Prog::AfriMail = p {
        return AFRI_MAIL;
    }
    if let Prog::AfriSync = p {
        return AFRI_SYNC;
    }
    if let Prog::AfriPair = p {
        return AFRI_PAIR;
    }
    if let Prog::AfriAiCluster = p {
        return AFRI_AI_CLUSTER;
    }
    // SAFETY: each pair of labels brackets one program's machine code in .text.
    unsafe {
        let (a, b) = match p {
            Prog::Recv => (&proc_prog_recv as *const u8, &proc_prog_recv_end as *const u8), // c2: a code label's own address
            Prog::Send => (&proc_prog_send as *const u8, &proc_prog_send_end as *const u8), // c2: a code label's own address
            Prog::EpRecv => (&proc_prog_eprecv as *const u8, &proc_prog_eprecv_end as *const u8), // c2: a code label's own address
            Prog::EpSendA => (&proc_prog_epsenda as *const u8, &proc_prog_epsenda_end as *const u8), // c2: a code label's own address
            Prog::EpSendB => (&proc_prog_epsendb as *const u8, &proc_prog_epsendb_end as *const u8), // c2: a code label's own address
            Prog::Worker => (&proc_prog_worker as *const u8, &proc_prog_worker_end as *const u8), // c2: a code label's own address
            Prog::Sleep => (&proc_prog_sleep as *const u8, &proc_prog_sleep_end as *const u8), // c2: a code label's own address
            Prog::Sleep1s => (&proc_prog_sleep1s as *const u8, &proc_prog_sleep1s_end as *const u8), // c2: a code label's own address
            Prog::Edit => (&proc_prog_edit as *const u8, &proc_prog_edit_end as *const u8), // c2: a code label's own address
            Prog::Fault => (&proc_prog_fault as *const u8, &proc_prog_fault_end as *const u8), // c2: a code label's own address
            Prog::Rt79 => (&proc_prog_rt79 as *const u8, &proc_prog_rt79_end as *const u8), // c2: a code label's own address
            Prog::Gui => (&proc_prog_gui as *const u8, &proc_prog_gui_end as *const u8), // c2: a code label's own address
            Prog::Vmo => (&proc_prog_vmo as *const u8, &proc_prog_vmo_end as *const u8), // c2: a code label's own address
            Prog::Uptr => (&proc_prog_uptr as *const u8, &proc_prog_uptr_end as *const u8), // c2: a code label's own address
            Prog::AcSet => (&proc_prog_acset as *const u8, &proc_prog_acset_end as *const u8), // c2: a code label's own address
            Prog::Cell => (&proc_prog_cell as *const u8, &proc_prog_cell_end as *const u8), // c2: a code label's own address
            Prog::NoCell => (&proc_prog_nocell as *const u8, &proc_prog_nocell_end as *const u8), // c2: a code label's own address
            Prog::Net3 => (&proc_prog_net3 as *const u8, &proc_prog_net3_end as *const u8), // c2: a code label's own address
            Prog::Net3b => (&proc_prog_net3b as *const u8, &proc_prog_net3b_end as *const u8), // c2: a code label's own address
            Prog::WallEgress => (&proc_prog_wallegress as *const u8, &proc_prog_wallegress_end as *const u8), // c2: a code label's own address
            Prog::S3Multi => (&proc_prog_s3multi as *const u8, &proc_prog_s3multi_end as *const u8), // c2: a code label's own address
            Prog::Rt3 => (&proc_prog_rt3 as *const u8, &proc_prog_rt3_end as *const u8), // c2: a code label's own address
            Prog::Text3 => (&proc_prog_text3 as *const u8, &proc_prog_text3_end as *const u8), // c2: a code label's own address
            Prog::ZlSpin => (&proc_prog_zl_spin as *const u8, &proc_prog_zl_spin_end as *const u8), // c2: a code label's own address
            Prog::ZlRecv => (&proc_prog_zl_recv as *const u8, &proc_prog_zl_recv_end as *const u8), // c2: a code label's own address
            Prog::ZlSend => (&proc_prog_zl_send as *const u8, &proc_prog_zl_send_end as *const u8), // c2: a code label's own address
            Prog::ZlVmo => (&proc_prog_zl_vmo as *const u8, &proc_prog_zl_vmo_end as *const u8), // c2: a code label's own address
            Prog::SmpWorker => (&proc_prog_smp_worker as *const u8, &proc_prog_smp_worker_end as *const u8), // c2: a code label's own address
            Prog::WdSleeper => (&proc_prog_wd_sleeper as *const u8, &proc_prog_wd_sleeper_end as *const u8), // c2: a code label's own address
            Prog::WdHang => (&proc_prog_wd_hang as *const u8, &proc_prog_wd_hang_end as *const u8), // c2: a code label's own address
            Prog::RustApp | Prog::NiaVm | Prog::AfriHttpd | Prog::AfriDns | Prog::AfriDhcpd | Prog::AfriRelay | Prog::AfriMail | Prog::AfriSync | Prog::AfriPair | Prog::AfriAiCluster => unreachable!(),
            #[cfg(feature = "test-apps")]
            Prog::NiaVmSandbox => unreachable!(),
        };
        core::slice::from_raw_parts(a, b as usize - a as usize) // uaccess: the kernel's own program code
    }
}

/// One read-only row per process slot, for the shell's `ps` (PC track step 2):
/// (state name, preemptible-by-the-timer was ever used, timer slices taken).
pub fn table() -> [(&'static str, u64); N] {
    let mut out = [("free", 0u64); N];
    for (o, p) in out.iter_mut().zip(procs().iter()) {
        let name = match p.state {
            State::Free => "free",
            State::Runnable => "runnable",
            State::BlockedSend => "blk-send",
            State::BlockedRecv => "blk-recv",
            State::Unstarted => "unstarted",
            State::InCall => "in-call",
            State::WaitChan => "wait-chan",
            State::WaitGate => "wait-gate",
            State::Dead => "dead",
        };
        *o = (name, p.slices);
    }
    out
}

/// Shell command: `watchdog [status|on|off|threshold <warn_ms> <kill_ms>|snooze <pid>|reset|selftest]`.
pub fn watchdog_cmd(args: &str) {
    let mut w = args.split_whitespace();
    match w.next() {
        None | Some("status") => {
            let (wm, km) = crate::watchdog::thresholds();
            let (warns, recs, trips) = crate::watchdog::stats();
            crate::kprintln!(
                "[watchdog] enabled={} warn_ms={} kill_ms={} warnings={} recoveries={} loop_trips={}",
                crate::watchdog::enabled(), wm, km, warns, recs, trips
            );
            for slot in 0..N {
                if crate::watchdog::is_active(slot) {
                    let mut nb = [0u8; 24];
                    let n = crate::watchdog::slot_name(slot, &mut nb);
                    let nm = core::str::from_utf8(&nb[..n]).unwrap_or("app");
                    let age = wd_now_ms().saturating_sub(crate::watchdog::last_beat_ms(slot));
                    crate::kprintln!(
                        "[watchdog] P{} name={} blocked={} warned={} age_ms={}",
                        slot, nm, crate::watchdog::is_blocked(slot), crate::watchdog::is_warned(slot), age
                    );
                }
            }
        }
        Some("on") => {
            crate::watchdog::set_enabled(true);
            crate::kprintln!("[watchdog] enabled=true");
        }
        Some("off") => {
            crate::watchdog::set_enabled(false);
            crate::kprintln!("[watchdog] enabled=false");
        }
        Some("reset") => {
            crate::watchdog::reset_history();
            crate::kprintln!("[watchdog] loop-breaker history reset");
        }
        Some("selftest") => {
            let ok = crate::watchdog::selftest();
            crate::kprintln!("[watchdog] selftest: {}", if ok { "PASS" } else { "FAIL" });
        }
        Some("threshold") => {
            let warn = w.next().and_then(|s| s.parse::<u64>().ok());
            let kill = w.next().and_then(|s| s.parse::<u64>().ok());
            match (warn, kill) {
                (Some(wm), Some(km)) if crate::watchdog::set_thresholds(wm, km) => {
                    crate::kprintln!("[watchdog] thresholds updated: warn_ms={} kill_ms={}", wm, km);
                }
                _ => {
                    crate::kprintln!("watchdog threshold: usage 'watchdog threshold <warn_ms>=50.. <kill_ms>'");
                }
            }
        }
        Some("snooze") => match w.next().and_then(|s| s.parse::<usize>().ok()) {
            Some(pid) if crate::watchdog::is_active(pid) => {
                crate::watchdog::snooze(pid, wd_now_ms());
                crate::desk::set_watchdog_hung(false);
                crate::kprintln!("[watchdog] P{} snoozed for {} ms", pid, crate::watchdog::SNOOZE_MS);
            }
            _ => crate::kprintln!("watchdog snooze: give an active process id"),
        },
        _ => crate::kprintln!("watchdog: use status|on|off|threshold <warn_ms> <kill_ms>|snooze <pid>|reset|selftest"),
    }
}

/// Rig-only SMP multi-worker + preempt UI + parallel worker stress check (`pc-smp-cores`).
pub fn smp_stress_cmd() {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        crate::kprintln!("[smpstress] refused: only the test rig (fw_cfg opt/afrisovera/test-grants) may run smpstress");
        return;
    }
    let frames0 = frame::used_frames();
    let sw0 = TIMER_SWITCHES.load(Ordering::Relaxed);
    let mut spawned = 0usize;
    for _ in 0..4 {
        if let Some(slot) = spawn_with(code(Prog::SmpWorker), &[], &[], true) {
            wd_set_name(slot, b"smp-worker", false, false);
            spawned += 1;
        }
    }
    let done = run_all();
    let sw1 = TIMER_SWITCHES.load(Ordering::Relaxed);
    let (got, expected, ap_jobs) = crate::smp::parallel_mix64_bench(64);
    let frames1 = frame::used_frames();
    crate::kprintln!(
        "[smpstress] workers={}/{} timer_switches={} par_ok={} ap_jobs={} frames in use {} before and {} after ({})",
        done,
        spawned,
        sw1.saturating_sub(sw0),
        if got == expected { 1 } else { 0 },
        ap_jobs,
        frames0,
        frames1,
        if frames0 == frames1 { "ok" } else { "LEAK" }
    );
}

/// Rig-only Watchdog recovery + loop-breaker end-to-end check (`pc-watchdog-recovery`).
pub fn watchdog_test_cmd() {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        crate::kprintln!("[watchdogtest] refused: only the test rig (fw_cfg opt/afrisovera/test-grants) may run watchdogtest");
        return;
    }
    if !crate::desk::shown() {
        crate::kprintln!("[watchdogtest] the desk is not showing (open it with: gui)");
        return;
    }
    if !crate::watchdog::selftest() {
        crate::kprintln!("[watchdogtest] FAIL: unit selftest failed");
        return;
    }
    let (old_warn, old_kill) = crate::watchdog::thresholds();
    let old_en = crate::watchdog::enabled();
    crate::watchdog::set_enabled(true);
    crate::watchdog::reset_history();
    let _ = crate::watchdog::set_thresholds(200, 500);

    let (w0, r0, l0) = crate::watchdog::stats();
    let frames0 = frame::used_frames();
    let heap0 = crate::heap::held();
    let Some(sp) = spawn_with(code(Prog::WdSleeper), &[], &[Grant::Cell { title: b"wd-sleeper" }], true) else {
        let _ = crate::watchdog::set_thresholds(old_warn, old_kill);
        crate::watchdog::set_enabled(old_en);
        crate::kprintln!("[watchdogtest] FAIL: could not spawn sleeper");
        return;
    };
    wd_set_name(sp, b"wd-sleeper", true, true);
    let _ = run_all();
    let (w1, r1, l1) = crate::watchdog::stats();
    let sleeper_fp = (w1 - w0) + (r1 - r0) + (l1 - l0);

    let mut restarts = 0u32;
    let mut loop_trips = 0u32;
    let mut passes = 0u32;
    for _ in 0..5 {
        passes += 1;
        let Some(hp) = spawn_with(code(Prog::WdHang), &[], &[Grant::Cell { title: b"wd-hang" }], true) else {
            break;
        };
        wd_set_name(hp, b"wd-hang", true, true);
        let _ = run_all();
        if LAST_WD_LOOP_TRIP.load(Ordering::Acquire) {
            loop_trips += 1;
        }
        if LAST_WD_RESTART.load(Ordering::Acquire) {
            restarts += 1;
            continue;
        }
        break;
    }

    let (_, r2, _) = crate::watchdog::stats();
    let rec_delta = r2 - r1;
    let frames1 = frame::used_frames();
    let heap1 = crate::heap::held();
    let vmo_res = vmo_reserved_pages();

    crate::watchdog::reset_history();
    let _ = crate::watchdog::set_thresholds(old_warn, old_kill);
    crate::watchdog::set_enabled(old_en);

    crate::kprintln!(
        "[watchdogtest] sleeper_fp={} passes={} recoveries={} restarts={} loop_trips={} frames={}->{} heap={}->{} vmo_reserved={}",
        sleeper_fp, passes, rec_delta, restarts, loop_trips, frames0, frames1, heap0, heap1, vmo_res
    );
    if sleeper_fp == 0 && rec_delta == 3 && restarts == 2 && loop_trips == 1 && frames0 == frames1 && heap0 == heap1 && vmo_res == 0 {
        crate::kprintln!(
            "[watchdogtest] PASS: sleeper_fp=0 recoveries=3 restarts=2 loop_trips=1 frames in use {} before and {} after (ok)",
            frames0, frames1
        );
    } else {
        crate::kprintln!("[watchdogtest] FAIL: unexpected watchdog metrics");
    }
}
