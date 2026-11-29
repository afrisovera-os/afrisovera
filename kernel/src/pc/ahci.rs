//! AHCI (SATA) disks on the PC: roadmap PC step 3's first real driver (5 Nov 2026).
//!
//! Every PC chipset since ~2008 has an AHCI controller (PCI class 01:06:01), and QEMU's q35
//! board has one built in (ICH9, 00:1f.2), so this is the disk a PC kernel meets first.
//! One command slot, one PRD, polled: the same shape as the virtio-blk path it stands in
//! for (`read_sector` / `write_sector` of 512 bytes), so the shared VFS needs no change.
//!
//! Safety rule for the user's disks: the VFS stores files on an AHCI disk only if sector 0
//! is blank or already carries the VFS marker. A disk with a boot sector, a partition table
//! or a file system (0x55AA at 510) is somebody's data (on QEMU, the UEFI boot disk itself)
//! and is listed but never written.
//! Multi-block commands (10 Nov 2026), as NVMe and the USB disks got on 9-10 Nov: on the storage
//! disk a read fetches up to 8 KiB (16 sectors, or 2 on a 4Kn drive) with one READ DMA EXT into
//! a read-ahead the next reads are served from, and the VFS's in-order save is gathered by device
//! block (a 4Kn drive's block read once, its eight sectors changed in place) into runs of up to
//! 8 KiB sent with one WRITE DMA EXT. Each way is checked once against one block at a time (reads
//! at start-up or claim, writes at the first save, read back); a mismatch or a refusal turns it off.

use crate::pci;
use core::ptr::{addr_of, addr_of_mut, read_volatile, write_volatile};

// --- HBA registers (AHCI 1.3.1, section 3) ---
const CAP: u64 = 0x00;
const GHC: u64 = 0x04;
const PI: u64 = 0x0C;
const CAP2: u64 = 0x24;
const BOHC: u64 = 0x28;
const VS: u64 = 0x10;
const GHC_AE: u32 = 1 << 31;
const P_CLB: u64 = 0x00;
const P_CLBU: u64 = 0x04;
const P_FB: u64 = 0x08;
const P_FBU: u64 = 0x0C;
const P_IS: u64 = 0x10;
const P_IE: u64 = 0x14;
const P_CMD: u64 = 0x18;
const P_TFD: u64 = 0x20;
const P_SIG: u64 = 0x24;
const P_SSTS: u64 = 0x28;
const P_SCTL: u64 = 0x2C;
const P_SERR: u64 = 0x30;
const P_CI: u64 = 0x38;
const CMD_ST: u32 = 1 << 0;
const CMD_FRE: u32 = 1 << 4;
const CMD_FR: u32 = 1 << 14;
const CMD_CR: u32 = 1 << 15;
const TFD_ERR: u32 = 1 << 0;
const TFD_DRQ: u32 = 1 << 3;
const TFD_BSY: u32 = 1 << 7;
const IS_TFES: u32 = 1 << 30;
const SIG_ATA: u32 = 0x0000_0101;

const ATA_READ_DMA_EXT: u8 = 0x25;
const ATA_WRITE_DMA_EXT: u8 = 0x35;
const ATA_IDENTIFY: u8 = 0xEC;
const ATA_FLUSH_CACHE: u8 = 0xE7;
const ATA_FLUSH_CACHE_EXT: u8 = 0xEA;

// --- DMA structures: statics in the kernel image; the HBA is given their device addresses through mem::dma_of and
// mem::dma_of_val (C2: identity until step 2, checked by phys_of), never their kernel addresses ---
#[repr(C, align(1024))]
struct CmdList([u32; 8 * 32]); // 32 headers of 8 dwords
#[repr(C, align(256))]
struct RecvFis([u8; 256]);
#[repr(C, align(128))]
struct CmdTable([u8; 0x80 + 16]); // CFIS/ACMD/reserved, then one PRD
#[repr(C, align(4096))]
struct Buf([u8; 4096]); // one logical sector: 512 B, or 4 KiB on a 4Kn drive

static mut CLIST: CmdList = CmdList([0; 256]);
static mut RFIS: RecvFis = RecvFis([0; 256]);
static mut CTBL: CmdTable = CmdTable([0; 0x80 + 16]);
static mut BUF: Buf = Buf([0; 4096]);
/// Each port's logical sector size in bytes (512, or 4096 on 4Kn drives; IDENTIFY word 106/117).
static mut LBS: [u32; 32] = [512; 32];

static mut ABAR: u64 = 0;
/// The ABAR's physical address, for the listing (ABAR holds the mmio::map pointer, which C2 step 2 moves to the MMIO
/// slot; as the NIC step's review A).
static mut ABAR_PA: u64 = 0;
static mut PCI_AT: (u8, u8, u8) = (0, 0, 0);
static mut PORTS: u32 = 0;
static mut VERSION: u32 = 0;
/// The port whose disk the VFS may use (`None` = no usable disk).
static mut DISK_PORT: Option<u32> = None;
/// AFR-0011 V2: a write that failed since the last `blk_flush` (sticky, the architect's rule 1).
static mut WERR: bool = false;
static mut DISK_SECTORS: u64 = 0;
/// AfriSovera's own GPT partition on DISK_PORT holding the VFS (first 512-byte sector, sectors);
/// (0, 0) = the whole disk. Set at boot when the partition already holds AFRIVFS1, or by
/// `formatpart sataN`; sector n of the VFS is then sector PART.0 + n of the disk.
static mut PART: (u64, u64) = (0, 0);
/// Every SATA disk found: (port, sectors, usable for storage).
static mut FOUND: [(u32, u64, bool); 32] = [(0, 0, false); 32];
/// A blank SATA disk (port, sectors), used only after `claimdisk sata`.
static mut BLANK: Option<(u32, u64)> = None;
static mut N_FOUND: usize = 0;
static mut MODEL: [u8; 40] = [b' '; 40];
/// Multi-block commands on DISK_PORT: the read-ahead (RA_N device blocks from RA_AT) and the
/// gathered writes (WB_N device blocks from WB_AT), 8 KiB each, each one PRD.
const RA_BYTES: usize = 8192;
// 4 KiB, not 8: an AHCI PRD needs only an even address, and the UEFI loader keeps no alignment above 4 KiB at run
// time (13 Nov 2026: an 8 KiB-aligned buffer ran 4 KiB off it, and the debug build's alignment check stops there).
#[repr(C, align(4096))]
struct Ahead([u8; RA_BYTES]);
static mut RA: Ahead = Ahead([0; RA_BYTES]);
static mut RA_AT: u64 = 0;
static mut RA_N: u32 = 0;
static mut WB: Ahead = Ahead([0; RA_BYTES]);
static mut WB_AT: u64 = 0;
static mut WB_N: u32 = 0;
/// 0 = not checked, 1 = on, 2 = off; reads and writes apart.
static mut MULTI: u8 = 0;
static mut MULTIW: u8 = 0;
/// Reads: sectors asked for, served from the read-ahead, multi-block commands, single-block ones.
static mut RSTATS: (u64, u64, u64, u64) = (0, 0, 0, 0);
/// Writes: sectors written, multi-block commands, single-block ones.
static mut WSTATS: (u64, u64, u64) = (0, 0, 0);
/// Big copies (table_write_run): 0 = not tried, 1 = on, 2 = off (one sector at a time, as table_write).
static mut TRUN: u8 = 0;
/// Big copies sent in one command: runs, sectors.
static mut TSTATS: (u64, u64) = (0, 0);
/// Each port's volatile write cache (IDENTIFY word 85 bit 5: on): the flush command a save or an install step
/// ends with (FLUSH CACHE EXT when word 83 bit 13 says the drive has it, else FLUSH CACHE), 0 = no cache on.
/// What the drive acknowledged may still be only in that cache until the flush (14 Nov 2026, architect's A5 note).
static mut WCACHE: [u8; 32] = [0; 32];
/// Cache flushes sent, and how many the drive refused.
static mut FLUSHES: (u64, u64) = (0, 0);
/// Link resets (COMRESET) sent to bring a port back after a failed command left the drive busy.
static mut RESETS: u64 = 0;

fn hba(off: u64) -> u32 {
    // SAFETY: ABAR is mapped uncached by init before any caller runs.
    unsafe { read_volatile((ABAR + off) as *const u32) } // c2: an mmio::map address (virtual)
}
fn hba_w(off: u64, v: u32) {
    // SAFETY: as hba.
    unsafe { write_volatile((ABAR + off) as *mut u32, v) } // c2: an mmio::map address (virtual)
}
fn port(p: u32, off: u64) -> u32 {
    hba(0x100 + p as u64 * 0x80 + off)
}
fn port_w(p: u32, off: u64, v: u32) {
    hba_w(0x100 + p as u64 * 0x80 + off, v)
}

/// Poll `done` for up to `ms` milliseconds of real time. Before 12 Nov this was a count of 50
/// million polls, so how long a port had depended on the CPU and on how slow its register reads
/// were (seconds on one machine, a minute on another); IDE and NVMe already wait by the clock.
fn wait(ms: u64, mut done: impl FnMut() -> bool) -> bool {
    let (t0, hz) = (crate::timer::cycles(), crate::timer::hz().max(1));
    loop {
        if done() {
            return true;
        }
        if crate::timer::cycles().wrapping_sub(t0) > hz.saturating_mul(ms) / 1000 {
            return false;
        }
        core::hint::spin_loop();
    }
}

/// The limits, in milliseconds. ENGINE_MS: AHCI 10.1.2 gives a port 500 ms to stop its command
/// list (CR) and FIS receive (FR). DRIVE_MS: a drive still busy, or one coming back after a
/// COMRESET (a hard disk may have to spin up). CMD_MS: one ATA command, as long as Linux allows
/// one (30 s). HANDOFF_MS: AHCI 10.6.3, 25 ms for the firmware to start, then 2 s to finish.
const ENGINE_MS: u64 = 500;
const DRIVE_MS: u64 = 10_000;
const CMD_MS: u64 = 30_000;
const HANDOFF_MS: u64 = 2_100;

/// Stop a port's command engine (AHCI 10.1.2), so its list/FIS pointers may be changed.
fn stop(p: u32) -> bool {
    port_w(p, P_CMD, port(p, P_CMD) & !CMD_ST);
    if !wait(ENGINE_MS, || port(p, P_CMD) & CMD_CR == 0) {
        return false;
    }
    port_w(p, P_CMD, port(p, P_CMD) & !CMD_FRE);
    wait(ENGINE_MS, || port(p, P_CMD) & CMD_FR == 0)
}

/// Point port `p` at our command list and FIS area and start it.
fn start(p: u32) -> bool {
    if !stop(p) {
        return false;
    }
    let (cl, fb) = (crate::mem::dma_of_val(addr_of!(CLIST)), crate::mem::dma_of_val(addr_of!(RFIS)));
    port_w(p, P_CLB, cl as u32);
    port_w(p, P_CLBU, (cl >> 32) as u32);
    port_w(p, P_FB, fb as u32);
    port_w(p, P_FBU, (fb >> 32) as u32);
    port_w(p, P_SERR, 0xFFFF_FFFF);
    port_w(p, P_IS, 0xFFFF_FFFF);
    port_w(p, P_IE, 0); // polled
    port_w(p, P_CMD, port(p, P_CMD) | CMD_FRE);
    port_w(p, P_CMD, port(p, P_CMD) | CMD_ST);
    true
}

/// One ATA command through slot 0 with one PRD over BUF (one logical sector). Returns success.
fn command(p: u32, ata: u8, lba: u64, write: bool) -> bool {
    xfer(p, ata, lba, 1, addr_of!(BUF).cast::<u8>(), write)
}

/// One ATA command of `k` logical sectors through slot 0 with one PRD over `buf` (BUF, RA or WB:
/// physically contiguous, k * sector size bytes; null for a command without data, the flush). Returns success.
/// The device address is made here, once (C2: mem::dma_of over the transfer's bytes, failing closed).
fn xfer(p: u32, ata: u8, lba: u64, k: u32, buf: *const u8, write: bool) -> bool {
    if !wait(DRIVE_MS, || port(p, P_TFD) & (TFD_BSY | TFD_DRQ) == 0) {
        crate::kprintln!("[ahci] port {} busy", p);
        return false;
    }
    let ct = crate::mem::dma_of_val(addr_of!(CTBL));
    // SAFETY: the DMA structures are ours alone; the HBA reads them only after CI is set.
    unsafe {
        let t = &mut (*addr_of_mut!(CTBL)).0;
        t.fill(0);
        // Register H2D FIS
        t[0] = 0x27;
        t[1] = 0x80; // C: this is a command
        t[2] = ata;
        t[4] = lba as u8;
        t[5] = (lba >> 8) as u8;
        t[6] = (lba >> 16) as u8;
        t[7] = 0x40; // LBA mode
        t[8] = (lba >> 24) as u8;
        t[9] = (lba >> 32) as u8;
        t[10] = (lba >> 40) as u8;
        t[12] = k as u8; // sector count (0 would mean 65536 for a transfer: only the flush, which has no data, sends 0)
        t[13] = (k >> 8) as u8;
        // PRD 0: the buffer, byte count - 1
        let bytes = if ata == ATA_IDENTIFY { 512 } else { LBS[p as usize & 31] * k };
        let dba = if buf.is_null() { 0 } else { crate::mem::dma_of(buf, bytes as usize) };
        t[0x80..0x84].copy_from_slice(&(dba as u32).to_le_bytes());
        t[0x84..0x88].copy_from_slice(&((dba >> 32) as u32).to_le_bytes());
        // byte count - 1: IDENTIFY is always 512 bytes, data is one logical sector
        t[0x8C..0x90].copy_from_slice(&(bytes.max(1) - 1).to_le_bytes()); // unused when there is no PRD (the flush)
        let h = &mut (*addr_of_mut!(CLIST)).0;
        // CFL 5 dwords, W, PRDTL 1 (0 for a command with no data: the cache flush)
        h[0] = 5 | if write { 1 << 6 } else { 0 } | if k == 0 { 0 } else { 1 << 16 };
        h[1] = 0; // PRDBC
        h[2] = ct as u32;
        h[3] = (ct >> 32) as u32;
    }
    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    port_w(p, P_IS, 0xFFFF_FFFF);
    port_w(p, P_CI, 1);
    let ok = wait(CMD_MS, || port(p, P_CI) & 1 == 0 || port(p, P_IS) & IS_TFES != 0);
    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    if !ok || port(p, P_IS) & IS_TFES != 0 || port(p, P_TFD) & TFD_ERR != 0 {
        crate::kprintln!(
            "[ahci] port {} command {:#04x} lba {} failed (IS {:#x}, TFD {:#x})",
            p, ata, lba, port(p, P_IS), port(p, P_TFD)
        );
        // recover the port for the next command
        recover(p);
        return false;
    }
    true
}

/// COMRESET (AHCI 10.4.2: PxSCTL.DET = 1 for at least 1 ms, then 0; PxCMD.ST must be clear)
/// and wait up to a second for the link. Returns whether the link is up (PxSSTS.DET = 3).
fn comreset(p: u32) -> bool {
    port_w(p, P_SCTL, (port(p, P_SCTL) & !0xF) | 1);
    crate::timer::busywait_ms(2);
    port_w(p, P_SCTL, port(p, P_SCTL) & !0xF);
    let (t0, hz) = (crate::timer::cycles(), crate::timer::hz().max(1));
    while port(p, P_SSTS) & 0xF != 3 && crate::timer::cycles() - t0 < hz {
        core::hint::spin_loop();
    }
    port(p, P_SSTS) & 0xF == 3
}

/// Bring a port back after a failed command (AHCI 6.2.2.1/6.2.2.2): stop its engine and, when the
/// drive is idle, start it again. When the engine does not stop, or the drive still holds BSY or
/// DRQ, a plain restart would leave every later command "busy": send a COMRESET first.
fn recover(p: u32) {
    let stopped = stop(p);
    if stopped && port(p, P_TFD) & (TFD_BSY | TFD_DRQ) == 0 {
        start(p);
        return;
    }
    crate::kprintln!(
        "[ahci] port {}: {} (TFD {:#x}), resetting the link (COMRESET)",
        p, if stopped { "the drive is still busy after the failed command" } else { "the command engine did not stop" }, port(p, P_TFD)
    );
    // SAFETY: single core, kernel context.
    unsafe { RESETS += 1 };
    // stop() cleared ST even when CR stayed set, as COMRESET needs
    let back = comreset(p) && wait(DRIVE_MS, || port(p, P_TFD) & (TFD_BSY | TFD_DRQ) == 0);
    port_w(p, P_SERR, 0xFFFF_FFFF);
    if back && start(p) {
        crate::kprintln!("[ahci] port {}: the drive answered the reset and is ready again", p);
    } else {
        crate::kprintln!(
            "[ahci] port {}: no answer after the reset (SSTS {:#x}, TFD {:#x}); later commands on it will fail",
            p, port(p, P_SSTS), port(p, P_TFD)
        );
    }
}

fn buf() -> &'static mut [u8; 4096] {
    // SAFETY: single core, kernel context; only one command is ever in flight.
    unsafe { &mut (*addr_of_mut!(BUF)).0 }
}

/// Asili v0 BINDS (pc/hwdb.rs): the probe below decides from this table.
pub(crate) const BINDS: &[crate::hwdb::Part] = &[crate::hwdb::pci_class(0x01_06_01, 0xFF_FF_FF, "AHCI SATA controller")];

/// The PCI function this driver took, for `hwscan`.
pub fn at() -> Option<(u8, u8, u8)> {
    // SAFETY: scalar reads of boot-time state.
    unsafe { ({ PCI_AT } != (0, 0, 0)).then_some(PCI_AT) }
}

/// Find the controller, bring up every SATA disk, and choose the one the VFS may use.
pub fn init() {
    let Some((b, d, f)) = pci::find_by(8, |b, d, f, id| crate::hwdb::pci_part(BINDS, b, d, f, id).is_some()) else { return };
    let abar = (pci::cfg_read32(b, d, f, 0x24) & !0xF) as u64; // BAR5 (always 32-bit in AHCI)
    // the registers through the one door (C2): uncached, refused by name if the ABAR overlaps RAM
    let regs = if abar == 0 { None } else { crate::mmio::map(abar, 0x1100, crate::mmio::Kind::Uncached, "ahci-sata") };
    if regs.is_none() {
        crate::kprintln!("[ahci] controller at {:02x}:{:02x}.{} has no usable ABAR", b, d, f);
        return;
    }
    pci::enable(b, d, f, 0x406); // memory decoding + bus mastering, INTx off (polled)
    // SAFETY: init runs once at boot, single core, before any reader.
    unsafe {
        ABAR = regs.map_or(0, |p| p as u64);
        ABAR_PA = abar;
        PCI_AT = (b, d, f);
    }
    // take the controller from the firmware (BIOS/OS handoff, AHCI 10.6) when it offers one
    if hba(CAP2) & 1 != 0 {
        hba_w(BOHC, hba(BOHC) | 1 << 1); // OS owned
        if !wait(HANDOFF_MS, || hba(BOHC) & 1 == 0) {
            crate::kprintln!("[ahci] the firmware did not release the controller; continuing");
        }
    }
    hba_w(GHC, hba(GHC) | GHC_AE);
    // a 32-bit-only HBA cannot reach DMA structures above 4 GiB
    // the LAST byte each structure's device range reaches (the driver engineer's review A: an 8 KiB RA or WB could
    // start below 4 GiB and end above it); a refusal reads as never reachable
    fn last<T>(p: *const T) -> u64 {
        let n = core::mem::size_of::<T>();
        crate::mem::dma_check_of(p, n).map_or(u64::MAX, |a| a + n as u64 - 1)
    }
    if hba(CAP) & 1 << 31 == 0 && [last(addr_of!(CLIST)), last(addr_of!(RFIS)), last(addr_of!(CTBL)), last(addr_of!(BUF)), last(addr_of!(RA)), last(addr_of!(WB))].iter().any(|&a| a >> 32 != 0) {
        crate::kprintln!("[ahci] the controller has 32-bit DMA and our buffers are above 4 GiB: not used");
        return;
    }
    let pi = hba(PI);
    // SAFETY: as above.
    unsafe {
        PORTS = pi;
        VERSION = hba(VS);
    }
    let cap = hba(CAP);
    // Every port whose link is down (a sleeping SSD after a cold boot, or nothing plugged in) gets its COMRESET
    // and up to a second to come up, as before, but ALL AT ONCE (performance plan, 13 Nov 2026): one port at a
    // time cost a full second per EMPTY port, 4.0 s of a 5.1 s PC boot on QEMU's six-port controller, and the
    // same on a laptop with unused SATA ports. The wait ends early once every reset port has a link, and a port
    // whose PxSSTS.DET stays 0 (no device even detected) for 100 ms in a row after its COMRESET is given up
    // (Linux's debounce length; driver engineer's condition): a port that shows DET 1 or 3 at any point keeps
    // the whole second, for a drive still powering up after a cold boot.
    // A controller with staggered spin-up (CAP.SSS: desktops and servers with several hard disks) keeps the old
    // path, one port at a time, so the motors start one after another as SSS asks (driver engineer, 13 Nov).
    let sss = cap & 1 << 27 != 0;
    let mut reset = 0u32;
    if !sss {
        for p in 0..32u32 {
            if pi & (1 << p) == 0 {
                continue;
            }
            // power the device on (cold presence detect)
            if cap & 1 << 24 != 0 && port(p, P_CMD) & 1 << 2 == 0 {
                port_w(p, P_CMD, port(p, P_CMD) | 1 << 2);
            }
            if port(p, P_SSTS) & 0xF != 3 {
                port_w(p, P_SCTL, (port(p, P_SCTL) & !0xF) | 1); // COMRESET (AHCI 10.4.2), held for 2 ms below
                reset |= 1 << p;
            }
        }
    }
    if reset != 0 {
        crate::timer::busywait_ms(2);
        for p in (0..32u32).filter(|p| reset & (1 << p) != 0) {
            port_w(p, P_SCTL, port(p, P_SCTL) & !0xF);
        }
        let (t0, hz) = (crate::timer::cycles(), crate::timer::hz().max(1));
        let mut seen = 0u32; // ports that showed DET 1 or 3 at least once: they keep the whole second
        loop {
            let waited = crate::timer::cycles() - t0;
            let mut pending = false;
            for p in (0..32u32).filter(|p| reset & (1 << p) != 0) {
                let det = port(p, P_SSTS) & 0xF;
                // DET 1 (device there, no link yet) or 3 (link up) is a device; 4 is the PHY switched off, which
                // a laptop's unused ports often report, and counts as nothing there (the driver engineer's rule)
                if det == 1 || det == 3 {
                    seen |= 1 << p;
                }
                if det != 3 && (seen & (1 << p) != 0 || waited < hz / 10) {
                    pending = true;
                }
            }
            if !pending || waited >= hz {
                break;
            }
            core::hint::spin_loop();
        }
        let waited_ms = (crate::timer::cycles() - t0) * 1000 / hz;
        // one line for real-hardware boots: how long the shared wait took and what each reset port showed
        crate::kprint!("[ahci] link wait {} ms; DET after reset:", waited_ms);
        for p in (0..32u32).filter(|p| reset & (1 << p) != 0) {
            crate::kprint!(" port {}={}", p, port(p, P_SSTS) & 0xF);
        }
        crate::kprintln!();
        if (0..32u32).any(|p| reset & (1 << p) != 0 && port(p, P_SSTS) & 0xF == 3) {
            crate::timer::busywait_ms(10); // let the drives settle before their first command
        }
    }
    for p in 0..32u32 {
        if pi & (1 << p) == 0 {
            continue;
        }
        if sss {
            // staggered spin-up: spin this device up and power it on, then reset and wait for it alone
            let want = 1 << 1 | if cap & 1 << 24 != 0 { 1 << 2 } else { 0 };
            if port(p, P_CMD) & want != want {
                port_w(p, P_CMD, port(p, P_CMD) | want);
            }
            if port(p, P_SSTS) & 0xF != 3 {
                if !comreset(p) {
                    continue; // nothing there
                }
                crate::timer::busywait_ms(10); // let the drive settle before its first command
                port_w(p, P_SERR, 0xFFFF_FFFF);
            }
        } else {
            if port(p, P_SSTS) & 0xF != 3 {
                continue; // nothing there
            }
            if reset & (1 << p) != 0 {
                port_w(p, P_SERR, 0xFFFF_FFFF);
            }
        }
        if port(p, P_SIG) != SIG_ATA {
            continue;
        }
        if !start(p) || !command(p, ATA_IDENTIFY, 0, false) {
            continue;
        }
        let id = buf();
        let w = |i: usize| u16::from_le_bytes([id[i * 2], id[i * 2 + 1]]) as u64;
        let logical = w(100) | w(101) << 16 | w(102) << 32 | w(103) << 48;
        // logical sector size: word 106 valid (bits 15:14 = 01) and bit 12 set -> words 117-118
        // hold it in 16-bit words (4Kn drives: 2048 words = 4096 bytes); else 512
        let lbs = if w(106) & 0xC000 == 0x4000 && w(106) & 1 << 12 != 0 { ((w(117) | w(118) << 16) * 2) as u32 } else { 512 };
        if !matches!(lbs, 512 | 1024 | 2048 | 4096) {
            crate::kprintln!("[ahci] port {}: {}-byte sectors, not supported", p, lbs);
            continue;
        }
        // SAFETY: as above.
        unsafe { LBS[p as usize] = lbs };
        // the volatile write cache: word 85 bit 5 (enabled), valid when words 82-87 are (word 83 bits 15:14 = 01);
        // FLUSH CACHE EXT when word 83 bit 13 says so, else FLUSH CACHE
        let valid = w(83) & 0xC000 == 0x4000;
        let wc = if valid && w(85) & 1 << 5 != 0 { if w(83) & 1 << 13 != 0 { ATA_FLUSH_CACHE_EXT } else { ATA_FLUSH_CACHE } } else { 0 };
        // SAFETY: as above.
        unsafe { WCACHE[p as usize] = wc };
        let sectors = logical * (lbs as u64 / 512); // in 512-byte sectors, what the VFS speaks
        let mut model = [b' '; 40];
        for i in 0..20 {
            model[i * 2] = id[54 + i * 2 + 1];
            model[i * 2 + 1] = id[54 + i * 2];
        }
        // Whose disk is it? Only a blank one or our own is ever written.
        // an internal disk is used on its own only if it is already ours; a blank one waits
        // for the owner to claim it (`claimdisk sata`)
        let read = command(p, ATA_READ_DMA_EXT, 0, false);
        let s0 = &buf()[..512];
        let whole = read && crate::vfs::is_ours(&s0);
        let blank = read && s0.iter().all(|&x| x == 0);
        // a disk with another system on it: used only through AfriSovera's own partition
        // (made by installpart, formatted by formatpart), never outside it
        // SAFETY: as above.
        let part = if read && !whole && !blank && unsafe { (*addr_of!(DISK_PORT)).is_none() } { find_part(p, sectors, lbs as u64) } else { None };
        let usable = whole || part.is_some();
        // SAFETY: as above.
        unsafe {
            if blank && (*addr_of!(BLANK)).is_none() {
                BLANK = Some((p, sectors));
            }
        }
        // SAFETY: as above.
        unsafe {
            if N_FOUND < 32 {
                FOUND[N_FOUND] = (p, sectors, usable);
                N_FOUND += 1;
            }
            if usable && (*addr_of!(DISK_PORT)).is_none() {
                DISK_PORT = Some(p);
                DISK_SECTORS = sectors;
                MODEL = model;
                if let Some((a, l)) = part {
                    PART = (a, l);
                    DISK_SECTORS = l;
                }
            }
        }
        crate::kprintln!(
            "[ahci] port {}: SATA disk, {} sectors ({} MiB), {}",
            p,
            sectors,
            sectors / 2048,
            if part.is_some() {
                "AfriSovera's partition (AFRIVFS1): used for storage, the rest left alone"
            } else if usable {
                "ours (AFRIVFS1): used for storage"
            } else if blank {
                "blank: not used unless claimed (claimdisk sata)"
            } else {
                "holds other data (boot disk?): left alone"
            }
        );
        if wc != 0 {
            crate::kprintln!(
                "[ahci] port {}: the drive has a volatile write cache: every save and install step ends with {}",
                p, if wc == ATA_FLUSH_CACHE_EXT { "FLUSH CACHE EXT" } else { "FLUSH CACHE" }
            );
        }
    }
    // SAFETY: as above.
    let n = unsafe { N_FOUND };
    crate::kprintln!(
        "[ahci] controller {:02x}:{:02x}.{} (AHCI {}.{}), {} port(s), {} disk(s)",
        b, d, f, hba(VS) >> 16, (hba(VS) >> 8) & 0xFF, pi.count_ones(), n
    );
    let _ = hba(CAP);
    if present() {
        multi_check();
    }
}

/// Device blocks per multi-block command on DISK_PORT (8 KiB over the sector size).
fn kmax() -> u32 {
    // SAFETY: scalar read.
    let Some(p) = (unsafe { DISK_PORT }) else { return 1 };
    (RA_BYTES as u64 / (per(p) * 512)) as u32
}

/// The device block after the storage area (its partition, or the whole disk).
fn end_block() -> u64 {
    // SAFETY: scalar reads.
    let Some(p) = (unsafe { DISK_PORT }) else { return 0 };
    // SAFETY: scalar reads.
    (unsafe { PART.0 + DISK_SECTORS }) / per(p)
}

/// When a disk is taken for storage: one READ of the first k blocks of the storage area must equal
/// the same blocks read one at a time, else multi-block reads stay off (and writes with them).
/// Reads only: safe on any disk. One line says which.
fn multi_check() {
    // SAFETY: single core, kernel/shell context; no command in flight.
    unsafe {
        (MULTI, MULTIW, RA_N, WB_N) = (0, 0, 0, 0);
        let Some(p) = DISK_PORT else { return };
        let first = PART.0 / per(p);
        let k = (kmax() as u64).min(end_block().saturating_sub(first)) as u32;
        if k < 2 {
            (MULTI, MULTIW) = (2, 2);
            return;
        }
        let ra = addr_of_mut!(RA.0).cast::<u8>();
        core::ptr::write_bytes(ra, 0xA5, RA_BYTES);
        let bs = LBS[p as usize & 31] as usize;
        let read_ok = xfer(p, ATA_READ_DMA_EXT, first, k, ra, false);
        let mut same = read_ok;
        for b in 0..k as u64 {
            if !same {
                break;
            }
            same = command(p, ATA_READ_DMA_EXT, first + b, false) && buf()[..bs] == core::slice::from_raw_parts(ra.add(b as usize * bs), bs)[..];
        }
        if same {
            (MULTI, RA_AT, RA_N) = (1, first, k);
            crate::kprintln!("[ahci] port {}: multi-block reads on (up to {} sectors per command; the first {} equal one at a time)", p, k, k);
        } else {
            (MULTI, MULTIW, RA_N) = (2, 2, 0);
            crate::kprintln!(
                "[ahci] port {}: multi-block reads off ({}): one sector per command",
                p,
                if read_ok { "they differed from one at a time" } else { "the disk refused one" }
            );
        }
    }
}

/// Device block `b` of DISK_PORT into BUF: from the read-ahead when it holds it, else a new
/// multi-block read of up to 8 KiB from it (once the check passed), else one block.
fn fetch(p: u32, b: u64) -> bool {
    // SAFETY: single core, kernel context, one command in flight.
    unsafe {
        RSTATS.0 += 1;
        let bs = LBS[p as usize & 31] as usize;
        if b >= RA_AT && b < RA_AT + RA_N as u64 {
            let off = (b - RA_AT) as usize * bs;
            buf()[..bs].copy_from_slice(&(&*addr_of!(RA.0))[off..off + bs]);
            RSTATS.1 += 1;
            return true;
        }
        if MULTI == 1 {
            let k = (kmax() as u64).min(end_block().saturating_sub(b)) as u32;
            if k > 1 {
                RA_N = 0;
                if xfer(p, ATA_READ_DMA_EXT, b, k, addr_of!(RA.0).cast::<u8>(), false) {
                    (RA_AT, RA_N) = (b, k);
                    buf()[..bs].copy_from_slice(&(&*addr_of!(RA.0))[..bs]);
                    RSTATS.2 += 1;
                    return true;
                }
                MULTI = 2;
                crate::kprintln!("[ahci] a multi-block read at sector {} was refused: one sector per command from now on", b);
            }
        }
        RSTATS.3 += 1;
        command(p, ATA_READ_DMA_EXT, b, false)
    }
}

/// Device block `b` of DISK_PORT was written from `src` (or the write failed): keep the read-ahead true.
fn ra_update(b: u64, src: &[u8], ok: bool) {
    // SAFETY: as fetch.
    unsafe {
        if b >= RA_AT && b < RA_AT + RA_N as u64 {
            if ok {
                let Some(p) = DISK_PORT else { return };
                let off = (b - RA_AT) as usize * LBS[p as usize & 31] as usize;
                (&mut (*addr_of_mut!(RA)).0)[off..off + src.len()].copy_from_slice(src);
            } else {
                RA_N = 0; // the disk's copy is unknown now
            }
        }
    }
}

/// Send the gathered writes: one WRITE DMA EXT when multi-block writes are on (the first one is
/// read back block by block and must be equal, else they go off and the run is rewritten one block
/// at a time), else one per block.
fn flush() -> bool {
    // SAFETY: as fetch.
    unsafe {
        let (at, k) = (WB_AT, WB_N);
        if k == 0 {
            return true;
        }
        WB_N = 0;
        let Some(p) = DISK_PORT else { return false };
        let wb = addr_of!(WB.0).cast::<u8>();
        let bs = LBS[p as usize & 31] as usize;
        let mut done = false;
        if k > 1 && MULTI == 1 && MULTIW != 2 {
            if xfer(p, ATA_WRITE_DMA_EXT, at, k, wb, true) {
                WSTATS.1 += 1;
                done = true;
                if MULTIW == 0 {
                    for j in 0..k as u64 {
                        let s = core::slice::from_raw_parts(wb.add(j as usize * bs), bs);
                        if !(command(p, ATA_READ_DMA_EXT, at + j, false) && buf()[..bs] == s[..]) {
                            done = false;
                            break;
                        }
                    }
                    MULTIW = if done { 1 } else { 2 };
                    if done {
                        crate::kprintln!("[ahci] port {}: multi-block writes on (up to {} sectors per command; the first {} read back equal)", p, kmax(), k);
                    } else {
                        crate::kprintln!("[ahci] port {}: multi-block writes off (read back differently: rewritten one sector per command)", p);
                    }
                }
            } else {
                MULTIW = 2;
                crate::kprintln!("[ahci] a multi-block write at sector {} was refused: one sector per command from now on", at);
            }
        }
        let mut ok = true;
        for j in 0..k as u64 {
            let s = core::slice::from_raw_parts(wb.add(j as usize * bs), bs);
            let good = done || {
                buf()[..bs].copy_from_slice(s);
                WSTATS.2 += 1;
                command(p, ATA_WRITE_DMA_EXT, at + j, true)
            };
            ra_update(at + j, s, good);
            ok = ok && good;
        }
        if !ok {
            WERR = true;
        }
        ok
    }
}

/// The drive's volatile write cache onto the medium (FLUSH CACHE EXT, or FLUSH CACHE): what it acknowledged
/// is then kept when power goes. True without a cache on.
fn cache_flush(p: u32) -> bool {
    // SAFETY: scalar read.
    let wc = unsafe { WCACHE[p as usize & 31] };
    if wc == 0 {
        return true;
    }
    let ok = xfer(p, wc, 0, 0, core::ptr::null(), false);
    // SAFETY: scalar counters.
    unsafe {
        FLUSHES.0 += 1;
        FLUSHES.1 += !ok as u64;
    }
    if !ok {
        crate::kprintln!("[ahci] port {}: the cache flush after a save or an install step failed: the last writes may still be only in the drive's cache", p);
    }
    ok
}

/// The end of an install step (gpt.rs Disk::settle): the storage disk's gathered writes out, then the cache flush.
pub fn settle(p: u32) -> bool {
    // SAFETY: scalar read.
    let ours = unsafe { DISK_PORT } == Some(p);
    (!ours || flush()) && cache_flush(p)
}

/// AFR-0011 V2 `blk_flush`: `settle` on the storage port (the gathered writes, then FLUSH CACHE EXT or FLUSH CACHE
/// when the drive's cache is on), each command bounded by CMD_MS (30 s) before the port's reset path. False when any
/// write failed since the last call (sticky). The test rig's `blkflush-hang` makes the cache flush wait out its
/// 30 s unanswered.
pub fn blk_flush() -> bool {
    // SAFETY: scalar read.
    let Some(p) = (unsafe { DISK_PORT }) else { return false };
    let settled = if crate::virtio::flush_hang_test() {
        let _ = flush();
        let _ = wait(CMD_MS, || false);
        crate::kprintln!("[ahci] port {}: the cache flush got no answer in 30 s (test rig)", p);
        false
    } else {
        settle(p)
    };
    // SAFETY: scalar statics.
    unsafe {
        let ok = settled && !WERR;
        WERR = false;
        ok
    }
}

/// `claimdisk sata`: take the blank SATA disk for the VFS (the owner asked for it).
pub fn claim() -> bool {
    // SAFETY: scalar state, shell context.
    unsafe {
        if let (None, Some((p, s))) = (DISK_PORT, *addr_of!(BLANK)) {
            DISK_PORT = Some(p);
            DISK_SECTORS = s;
            BLANK = None;
            keep_model(p);
            multi_check();
            return true;
        }
        false
    }
}

/// The model name of the disk on port `p` for lsahci, as init keeps it for a disk used from boot
/// (a disk taken later by claimdisk or formatpart is identified again here).
fn keep_model(p: u32) {
    if command(p, ATA_IDENTIFY, 0, false) {
        let id = buf();
        // SAFETY: scalar state, shell context.
        let m = unsafe { &mut *addr_of_mut!(MODEL) };
        for i in 0..20 {
            m[i * 2] = id[54 + i * 2 + 1];
            m[i * 2 + 1] = id[54 + i * 2];
        }
    }
}

/// At boot: AfriSovera's partition on port `p` in a healthy GPT, already formatted -> (first
/// sector, sectors) to use for the VFS.
fn find_part(p: u32, sectors: u64, lbs: u64) -> Option<(u64, u64)> {
    let (a, l) = crate::gpt::ours_sata(p, sectors, lbs)?;
    let mut s = [0u8; 512];
    if raw_read(p, a, &mut s) && crate::vfs::is_ours(&s) {
        crate::kprintln!("[ahci] port {}: AfriSovera's partition at sector {} ({} MiB) holds our files", p, a, l / 2048);
        return Some((a, l));
    }
    crate::kprintln!("[ahci] port {}: AfriSovera's partition at sector {} ({} MiB) is not formatted yet (formatpart sata{})", p, a, l / 2048, p);
    None
}

/// `formatpart sataN`: keep the VFS in AfriSovera's partition (first sector, sectors) of the
/// disk on port `p` from now on.
pub fn use_part(p: u32, a: u64, l: u64) -> bool {
    let Some(cap) = (0..32).filter_map(raw_disk).find(|d| d.0 == p).map(|d| d.1) else { return false };
    // SAFETY: scalar state, shell context.
    unsafe {
        if (*addr_of!(DISK_PORT)).is_some() || l == 0 || a.saturating_add(l) > cap {
            return false;
        }
        if (*addr_of!(BLANK)).is_some_and(|b| b.0 == p) {
            BLANK = None;
        }
        PART = (a, l);
        DISK_SECTORS = l;
        DISK_PORT = Some(p);
        for i in 0..N_FOUND {
            if FOUND[i].0 == p {
                FOUND[i].2 = true;
            }
        }
    }
    keep_model(p);
    multi_check();
    true
}

/// The disk in use and its partition: (port, first sector, sectors); sectors 0 = the whole disk.
pub fn part() -> Option<(u32, u64, u64)> {
    // SAFETY: scalar reads.
    unsafe { (*addr_of!(DISK_PORT)).map(|p| (p, PART.0, PART.1)) }
}

/// `tablerestore sataN` took AfriSovera's partition on port `p` out of the table: stop writing there.
pub fn release_part(p: u32) -> bool {
    // SAFETY: scalar state, shell context.
    unsafe {
        if DISK_PORT == Some(p) && PART.1 > 0 {
            // the partition is out of the table: nothing more is written there, not even a half save
            (WB_N, RA_N, MULTI, MULTIW) = (0, 0, 0, 0);
            DISK_PORT = None;
            DISK_SECTORS = 0;
            PART = (0, 0);
            for i in 0..N_FOUND {
                if FOUND[i].0 == p {
                    FOUND[i].2 = false;
                }
            }
            return true;
        }
    }
    false
}

pub fn present() -> bool {
    // SAFETY: scalar read.
    unsafe { (*addr_of!(DISK_PORT)).is_some() }
}

pub fn capacity() -> u64 {
    // SAFETY: scalar read.
    unsafe { DISK_SECTORS }
}

/// 512-byte sectors per logical sector of port `p`.
fn per(p: u32) -> u64 {
    // SAFETY: scalar read.
    (unsafe { LBS[p as usize & 31] } as u64 / 512).max(1)
}

pub fn read_sector(n: u64, out: &mut [u8; 512]) -> bool {
    // SAFETY: scalar read.
    let Some(p) = (unsafe { DISK_PORT }) else { return false };
    if n >= capacity() {
        return false;
    }
    // SAFETY: scalar read.
    let n = n + unsafe { PART.0 };
    // writes still gathered go to the disk before anything is read
    if !(flush() && fetch(p, n / per(p))) {
        return false;
    }
    let off = (n % per(p)) as usize * 512;
    out.copy_from_slice(&buf()[off..off + 512]);
    true
}

pub fn write_sector(n: u64, data: &[u8; 512]) -> bool {
    // SAFETY: scalar read.
    let Some(p) = (unsafe { DISK_PORT }) else { return false };
    if n >= capacity() {
        return false;
    }
    // the VFS saves its sectors in order, so a run of device blocks is gathered in WB (up to 8 KiB;
    // one block while multi-block writes are off). A 1, 2 or 4 KiB sector is read once when the
    // run reaches it and its 512-byte pieces changed in place. The run is sent when it is full and
    // its last block complete, on a gap, before any read, or at the VFS's last sector (or a lone
    // write past the VFS area: the self-test).
    let last = n >= 2 * crate::vfs::MAX_FILES as u64;
    // SAFETY: scalar read.
    let n = n + unsafe { PART.0 };
    // SAFETY: single core, kernel context, one command in flight.
    unsafe {
        let (per, bs) = (per(p), LBS[p as usize & 31] as usize);
        let (b, off) = (n / per, (n % per) as usize * 512);
        let cap = if MULTI == 1 && MULTIW != 2 { kmax() } else { 1 };
        let mut ok = true;
        let tail = WB_AT + WB_N as u64; // the block after the run
        if WB_N > 0 && b + 1 != tail && !(b == tail && WB_N < cap) {
            ok = flush();
        }
        let new = WB_N == 0 || b == WB_AT + WB_N as u64;
        // a new block's other sectors as they are on the disk (the read-ahead, kept equal to every
        // block flushed, or the disk)
        let got = !new || per == 1 || fetch(p, b);
        if got {
            let wb = &mut (*addr_of_mut!(WB)).0;
            if WB_N == 0 {
                WB_AT = b;
            }
            if new {
                if per > 1 {
                    let i = WB_N as usize * bs;
                    wb[i..i + bs].copy_from_slice(&buf()[..bs]);
                }
                WB_N += 1;
            }
            let i = (b - WB_AT) as usize * bs + off;
            wb[i..i + 512].copy_from_slice(data);
            WSTATS.0 += 1;
            if last || (off + 512 == bs && WB_N >= cap) {
                ok = flush() && ok;
            }
            if last {
                ok = cache_flush(p) && ok; // the save is on the medium, not only in the drive's cache
            }
        }
        if !(ok && got) {
            WERR = true; // AFR-0011 V2: remembered until the next blk_flush
        }
        ok && got
    }
}

/// Read-only view for `lsparts`: the i-th disk found (port, 512-byte sectors, sector bytes).
pub fn raw_disk(i: usize) -> Option<(u32, u64, u64)> {
    // SAFETY: scalar reads of boot-time state.
    unsafe {
        if i >= N_FOUND {
            return None;
        }
        let (p, s, _) = FOUND[i];
        Some((p, s, LBS[p as usize & 31] as u64))
    }
}

/// Read one 512-byte sector of the disk on port `p` whoever owns it (never writes).
pub fn raw_read(p: u32, n: u64, out: &mut [u8; 512]) -> bool {
    // the storage disk: gathered writes first, then through the read-ahead
    // SAFETY: scalar read.
    let ours = unsafe { DISK_PORT } == Some(p);
    if !(if ours { flush() && fetch(p, n / per(p)) } else { command(p, ATA_READ_DMA_EXT, n / per(p), false) }) {
        return false;
    }
    let off = (n % per(p)) as usize * 512;
    out.copy_from_slice(&buf()[off..off + 512]);
    true
}

/// Write one 512-byte sector of the disk on port `p` whoever owns it. ONLY installpart/tablerestore/bootcopy call
/// this (gpt.rs), and only after a matching table backup on a USB stick and the owner's code.
pub fn table_write(p: u32, n: u64, data: &[u8; 512]) -> bool {
    let Some(cap) = (0..32).filter_map(raw_disk).find(|d| d.0 == p).map(|d| d.1) else { return false };
    // SAFETY: scalar read.
    let ours = unsafe { DISK_PORT } == Some(p);
    if n >= cap || ours && !flush() || per(p) > 1 && !(if ours { fetch(p, n / per(p)) } else { command(p, ATA_READ_DMA_EXT, n / per(p), false) }) {
        return false;
    }
    let off = (n % per(p)) as usize * 512;
    buf()[off..off + 512].copy_from_slice(data);
    let ok = command(p, ATA_WRITE_DMA_EXT, n / per(p), true);
    if ours {
        // SAFETY: scalar read.
        let bs = unsafe { LBS[p as usize & 31] } as usize;
        ra_update(n / per(p), &buf()[..bs], ok);
    }
    ok
}

/// Write `data` (1 to 16 whole 512-byte sectors) from sector `n` of the disk on port `p` whoever owns
/// it: ONE WRITE DMA EXT, then ONE READ DMA EXT and compared, so installdisk and bootcopy do not send a
/// command for every sector. WB carries the run and RA the read back (the storage disk's gathered
/// writes go out first and its read-ahead is dropped). A run refused or read back different is written
/// again one sector at a time (table_write) and runs stay off until power-off, with one line; a disk
/// with sectors bigger than 512 bytes always goes one sector at a time. The same callers and the same
/// rule as table_write.
pub fn table_write_run(p: u32, n: u64, data: &[u8]) -> bool {
    let c = data.len() / 512;
    if c == 0 || c * 512 != data.len() || c * 512 > RA_BYTES {
        return false;
    }
    let Some(cap) = (0..32).filter_map(raw_disk).find(|d| d.0 == p).map(|d| d.1) else { return false };
    let single = || data.chunks_exact(512).enumerate().all(|(j, s)| table_write(p, n + j as u64, s.try_into().unwrap()));
    // SAFETY: single core, kernel/shell context, one command in flight; WB and RA are ours while
    // no write is gathered (flush) and the read-ahead is dropped.
    unsafe {
        if c == 1 || TRUN == 2 || per(p) > 1 {
            return single();
        }
        if n.saturating_add(c as u64) > cap || !flush() {
            return false;
        }
        RA_N = 0;
        let (wb, rb) = (addr_of_mut!(WB.0).cast::<u8>(), addr_of_mut!(RA.0).cast::<u8>());
        core::slice::from_raw_parts_mut(wb, data.len()).copy_from_slice(data);
        let ok = xfer(p, ATA_WRITE_DMA_EXT, n, c as u32, wb, true)
            && xfer(p, ATA_READ_DMA_EXT, n, c as u32, rb, false)
            && core::slice::from_raw_parts(rb, data.len()) == data;
        if !ok {
            crate::kprintln!(
                "[ahci] port {}: {} sectors written in one command were refused or read back different, so big copies go one sector at a time from now on",
                p, c
            );
            TRUN = 2;
            return single();
        }
        TRUN = 1;
        TSTATS.0 += 1;
        TSTATS.1 += c as u64;
        true
    }
}

/// `lsahci`: the controller and every disk on it.
pub fn list() {
    // SAFETY: scalar reads of boot-time state.
    let (abar, (b, d, f), ports, vs, n) = unsafe { (ABAR_PA, PCI_AT, PORTS, VERSION, N_FOUND) };
    if abar == 0 {
        crate::kprintln!("ahci: no AHCI controller");
        return;
    }
    crate::kprintln!(
        "ahci: controller {:02x}:{:02x}.{} ABAR {:#x}, AHCI {}.{}, ports implemented {:#x}",
        b, d, f, abar, vs >> 16, (vs >> 8) & 0xFF, ports
    );
    for i in 0..n {
        // SAFETY: as above.
        let (p, s, usable) = unsafe { FOUND[i] };
        crate::kprintln!(
            "  port {}: {} sectors ({} MiB){}",
            p,
            s,
            s / 2048,
            if usable || unsafe { DISK_PORT } == Some(p) {
                "  <- storage"
            } else if unsafe { *addr_of!(BLANK) }.is_some_and(|b| b.0 == p) {
                "  (blank: claimdisk sata to use it)"
            } else {
                "  (other data, read-only to us)"
            }
        );
    }
    if present() {
        // SAFETY: as above.
        let m = unsafe { &*addr_of!(MODEL) };
        let model = core::str::from_utf8(m).unwrap_or("?").trim();
        crate::kprintln!("  storage disk model: {}", model);
        // SAFETY: scalar reads.
        let (r, w, mr, mw) = unsafe { (RSTATS, WSTATS, MULTI, MULTIW) };
        let word = |s: u8| match s { 1 => "on", 2 => "off", _ => "not checked yet" };
        crate::kprintln!("  reads: {} sector(s), {} from the read-ahead, {} multi-block command(s), {} single ({})", r.0, r.1, r.2, r.3, word(mr));
        crate::kprintln!("  writes: {} sector(s), {} multi-block command(s), {} single ({})", w.0, w.1, w.2, word(mw));
        if let Some((p, a, l)) = part().filter(|x| x.2 > 0) {
            crate::kprintln!("  storage: port {}, AfriSovera's partition, sectors {}-{} ({} MiB); nothing outside it is written", p, a, a + l - 1, l / 2048);
        }
    }
    // SAFETY: scalar reads.
    let (tr, t) = unsafe { (TRUN, TSTATS) };
    if tr != 0 {
        crate::kprintln!(
            "  big copies (installdisk, bootcopy): {} run(s) in one command, {} sector(s), each read back ({})",
            t.0, t.1, if tr == 1 { "on" } else { "off" }
        );
    }
    // SAFETY: scalar reads of boot-time state and counters.
    let (wc, fl, found, disk) = unsafe { (*addr_of!(WCACHE), FLUSHES, *addr_of!(FOUND), DISK_PORT) };
    let cached = |p: &u32| wc[*p as usize & 31] != 0;
    // the storage disk's cache when it has one, else the first disk's that has one (an install target)
    if let Some(p) = disk.filter(cached).or_else(|| found[..n].iter().map(|d| d.0).find(cached)) {
        crate::kprintln!(
            "  volatile write cache: yes, {} Flush(es) sent (one at the end of every save and every install step; {} on port {})",
            fl.0,
            if wc[p as usize & 31] == ATA_FLUSH_CACHE_EXT { "FLUSH CACHE EXT" } else { "FLUSH CACHE" },
            p
        );
        if fl.1 > 0 {
            crate::kprintln!("  cache flushes the drive refused: {}", fl.1);
        }
    }
    // SAFETY: scalar read.
    let resets = unsafe { RESETS };
    if resets > 0 {
        crate::kprintln!("  link resets after a failed command left the drive busy: {}", resets);
    }
}
