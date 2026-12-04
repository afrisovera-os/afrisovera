//! Realtek RTS522A (`10ec:522a`) PCIe SD card reader driver (`rtsx-sd`).
//!
//! Clean-room `#![no_std]` driver written strictly from:
//! - SD Physical Layer Simplified Specification v3.01+ (SD commands `CMD0`/`CMD2`/`CMD3`/`CMD7`/
//!   `CMD8`/`CMD9`/`CMD16`/`CMD17`/`CMD18`/`CMD24`/`CMD25`/`ACMD41`, R1/R2/R3/R6/R7 responses,
//!   CID/CSD geometry, and write-protect rules)
//! - OpenBSD `sys/dev/pci/rtsx_pci.c`, `sys/dev/ic/rtsx.c`, and `sys/dev/ic/rtsxreg.h` (`ISC`
//!   license) for PCIe BAR0 MMIO (`HCBAR`, `HCBCTLR`, `HDBAR`, `HDBCTLR`, `HAIMR`, `BIPR`,
//!   `BIER`) and indirect card/PHY register offsets and sequencing facts
//!
//! Hardware status: not yet tried on real hardware (QEMU has no `10ec:522a` PCIe device).
//! ZERO Linux GPL `rtsx_pcr.c` code.

use core::ptr::{addr_of, addr_of_mut, read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::hwdb::{self, Part};
use crate::rtsx_proto::{
    self, check_claim_allowed, check_write_allowed, classify_sector0, decode_csd, encode_sg_desc,
    read_sd_blocks, read_sd_single_fifo, sd_card_startup, verify_multi_vs_single,
    write_sd_blocks, write_sd_single_fifo, CardInfo, CmdRing, MediaKind, ProtoErr, RtsxIo,
    WriteGuardReason, BIER, BIPR, BIPR_CMD_DONE, BIPR_DATA_DONE, BIPR_SD_EXIST,
    BIPR_SD_WRITE_PROTECT, BIPR_TRANS_FAIL, BIPR_TRANS_OK, CMD_RING_MAX, DMA_BUF_MAX, HAIMR,
    HCBAR, HCBCTLR, HCBCTLR_STOP_CMD, HDBAR, HDBCTLR, HDBCTLR_ADMA_MODE, HDBCTLR_DMA_READ,
    HDBCTLR_STOP_DMA, HDBCTLR_TRIG_DMA, REG_DMA_CTL, REG_PPBUF_BASE2, REG_SD_BLOCK_CNT_H,
    REG_SD_BLOCK_CNT_L, REG_SD_CMD0, REG_SD_CMD1, REG_SD_CMD2, REG_SD_CMD3, REG_SD_CMD4,
    REG_SD_TRANSFER, SD_TRANSFER_END, SD_TRANSFER_START,
};
use crate::{mem, mmio, pci, timer};

/// Exact PCI match table (Realtek RTS522A/5227/5229/525A PCIe card readers; never a broad `10ec` mask).
pub(crate) const BINDS: &[Part] = &[
    hwdb::pci(0x10EC, 0x522A, "Realtek RTS522A PCIe card reader"),
    hwdb::pci(0x10EC, 0x5227, "Realtek RTS5227 PCIe card reader"),
    hwdb::pci(0x10EC, 0x5229, "Realtek RTS5229 PCIe card reader"),
    hwdb::pci(0x10EC, 0x525A, "Realtek RTS525A PCIe card reader"),
];

const BAR0_LEN: u64 = 0x1000;
const RA_MAX: usize = 16;

static CONTROLLER: AtomicBool = AtomicBool::new(false);
static USED: AtomicBool = AtomicBool::new(false);

static mut BDF: (u8, u8, u8) = (0, 0, 0);
static mut BAR0_PHYS: u64 = 0;
static mut MMIO_VIRT: u64 = 0;
static mut CARD: Option<CardInfo> = None;
static mut KIND: MediaKind = MediaKind::EmptySlot;
static mut MULTI_OK: bool = false;
static mut WERR: bool = false;
static mut SKIP_REASON: Option<&'static str> = None;

static mut RA: [u8; RA_MAX * 512] = [0; RA_MAX * 512];
static mut RA_AT: u64 = 0;
static mut RA_N: u32 = 0;
static mut STATS: (u64, u64, u64, u64) = (0, 0, 0, 0);
static mut WSTATS: (u64, u64, u64) = (0, 0, 0);

#[repr(C, align(4096))]
struct CmdRingBuf([u32; CMD_RING_MAX]);
static mut CMD_RING: CmdRingBuf = CmdRingBuf([0; CMD_RING_MAX]);

#[repr(C, align(4096))]
struct SgBuf([[u32; 2]; 2]);
static mut SG_TABLE: SgBuf = SgBuf([[0; 2]; 2]);

#[repr(C, align(4096))]
struct DmaBuf([u8; DMA_BUF_MAX]);
static mut DMA_BUF: DmaBuf = DmaBuf([0; DMA_BUF_MAX]);

fn dma_buf_below_4g<T>(p: *const T, len: usize) -> bool {
    mem::dma_check_of(p, len)
        .and_then(|a| a.checked_add(len.saturating_sub(1) as u64).ok_or("overflow"))
        .is_ok_and(|end| end >> 32 == 0)
}

/// Pure helper checking that all 32-bit DMA buffers are accepted by `mem::dma_check_of` and end below 4 GiB.
pub fn dma_addrs_below_4g(checks: [Result<u64, &'static str>; 3], lens: [usize; 3]) -> bool {
    checks.iter().zip(lens.iter()).all(|(res, &len)| {
        len > 0
            && res
                .and_then(|a| a.checked_add((len - 1) as u64).ok_or("overflow"))
                .is_ok_and(|end| end >> 32 == 0)
    })
}

fn all_dma_below_4g() -> bool {
    dma_buf_below_4g(addr_of!(CMD_RING), core::mem::size_of::<CmdRingBuf>())
        && dma_buf_below_4g(addr_of!(SG_TABLE), core::mem::size_of::<SgBuf>())
        && dma_buf_below_4g(addr_of!(DMA_BUF), core::mem::size_of::<DmaBuf>())
}

struct LiveIo {
    base: u64,
    deadline: Option<u64>,
}

impl LiveIo {
    fn new(base: u64, timeout_us: u64) -> Self {
        Self {
            base,
            deadline: timer::deadline_us(timeout_us),
        }
    }
}

impl RtsxIo for LiveIo {
    fn rd32(&mut self, off: u64) -> u32 {
        if off + 4 > BAR0_LEN {
            return 0;
        }
        // SAFETY: `self.base` is mapped uncached via `mmio::map(..., BAR0_LEN, ...)`.
        unsafe { read_volatile((self.base + off) as *const u32) } // c2: an mmio::map address (virtual)
    }

    fn wr32(&mut self, off: u64, val: u32) {
        if off + 4 > BAR0_LEN {
            return;
        }
        // SAFETY: `self.base` is mapped uncached via `mmio::map(..., BAR0_LEN, ...)`.
        unsafe { write_volatile((self.base + off) as *mut u32, val) } // c2: an mmio::map address (virtual)
    }

    fn past_deadline(&self) -> bool {
        timer::past(self.deadline)
    }

    fn run_cmd_ring(&mut self, ring: &CmdRing) -> Result<(), ProtoErr> {
        let ctrl = ring.hcbctlr().ok_or(ProtoErr::RingEmpty)?;
        // SAFETY: single-core boot/shell context; CMD_RING is static and validated < 4 GiB.
        unsafe {
            let dst = &mut (*addr_of_mut!(CMD_RING)).0;
            dst[..ring.len].copy_from_slice(ring.as_slice());
        }
        core::sync::atomic::fence(Ordering::SeqCst);
        let ring_pa = mem::dma_of(addr_of!(CMD_RING), ring.len * 4);
        let ring_u32 = u32::try_from(ring_pa).map_err(|_| ProtoErr::BadDmaAddr)?;
        self.wr32(BIPR, BIPR_CMD_DONE | BIPR_TRANS_OK | BIPR_TRANS_FAIL);
        self.wr32(HCBAR, ring_u32);
        self.wr32(HCBCTLR, ctrl);
        for _ in 0..rtsx_proto::SPIN_CAP {
            let bipr = self.rd32(BIPR);
            if (bipr & BIPR_TRANS_FAIL) != 0 {
                self.wr32(HCBCTLR, HCBCTLR_STOP_CMD);
                self.wr32(BIPR, BIPR_CMD_DONE | BIPR_TRANS_FAIL);
                return Err(ProtoErr::TransferFailed);
            }
            if (bipr & (BIPR_CMD_DONE | BIPR_TRANS_OK)) != 0 {
                self.wr32(BIPR, BIPR_CMD_DONE | BIPR_TRANS_OK);
                return Ok(());
            }
            if self.past_deadline() {
                break;
            }
            core::hint::spin_loop();
        }
        self.wr32(HCBCTLR, HCBCTLR_STOP_CMD);
        Err(ProtoErr::Timeout)
    }

    fn run_dma(&mut self, read: bool, len: usize) -> Result<(), ProtoErr> {
        if len == 0 || len > DMA_BUF_MAX || len % 4 != 0 {
            return Err(ProtoErr::BadLength);
        }
        let buf_pa = mem::dma_of(addr_of!(DMA_BUF), len);
        let sg_desc = encode_sg_desc(buf_pa, len, true, false).ok_or(ProtoErr::BadDmaAddr)?;
        // SAFETY: single-core boot/shell context; SG_TABLE is static and validated < 4 GiB.
        unsafe {
            (*addr_of_mut!(SG_TABLE)).0[0] = sg_desc;
        }
        core::sync::atomic::fence(Ordering::SeqCst);
        let sg_pa = mem::dma_of(addr_of!(SG_TABLE), 8);
        let sg_u32 = u32::try_from(sg_pa).map_err(|_| ProtoErr::BadDmaAddr)?;
        self.wr32(BIPR, BIPR_DATA_DONE | BIPR_TRANS_OK | BIPR_TRANS_FAIL);
        self.wr32(HDBAR, sg_u32);
        let dir = if read { HDBCTLR_DMA_READ } else { 0 };
        self.wr32(HDBCTLR, HDBCTLR_TRIG_DMA | HDBCTLR_ADMA_MODE | dir);
        for _ in 0..rtsx_proto::SPIN_CAP {
            let bipr = self.rd32(BIPR);
            if (bipr & BIPR_TRANS_FAIL) != 0 {
                self.wr32(HDBCTLR, HDBCTLR_STOP_DMA);
                self.wr32(BIPR, BIPR_DATA_DONE | BIPR_TRANS_FAIL);
                return Err(ProtoErr::TransferFailed);
            }
            if (bipr & (BIPR_DATA_DONE | BIPR_TRANS_OK)) != 0 {
                self.wr32(BIPR, BIPR_DATA_DONE | BIPR_TRANS_OK);
                core::sync::atomic::fence(Ordering::SeqCst);
                return Ok(());
            }
            if self.past_deadline() {
                break;
            }
            core::hint::spin_loop();
        }
        self.wr32(HDBCTLR, HDBCTLR_STOP_DMA);
        Err(ProtoErr::Timeout)
    }

    fn copy_from_dma(&self, dst: &mut [u8]) {
        let n = dst.len().min(DMA_BUF_MAX);
        // SAFETY: DMA completed before this read.
        unsafe {
            dst[..n].copy_from_slice(&(&(*addr_of!(DMA_BUF)).0)[..n]);
        }
    }

    fn copy_to_dma(&mut self, src: &[u8]) {
        let n = src.len().min(DMA_BUF_MAX);
        // SAFETY: single-core boot/shell context before DMA starts.
        unsafe {
            (&mut (*addr_of_mut!(DMA_BUF)).0)[..n].copy_from_slice(&src[..n]);
        }
    }
}

/// Probe for Realtek RTS522A (`10ec:522a`) at boot. Quiet (`0` ms) when absent (`A0-5`).
pub fn init() {
    let Some((b, d, f)) = pci::find_by(8, |b, d, f, id| hwdb::pci_part(BINDS, b, d, f, id).is_some()) else {
        return;
    };
    let bar0_lo = pci::cfg_read32(b, d, f, 0x10);
    let bar0 = pci::bar_mem(b, d, f, 0);
    if bar0 == 0 || (bar0_lo & 1) != 0 || bar0.checked_add(BAR0_LEN).is_none() {
        // SAFETY: boot single-core before `sti`.
        unsafe { SKIP_REASON = Some("invalid or I/O BAR0") };
        crate::kprintln!("[rtsx] 10ec:522a at {:02x}:{:02x}.{} skipped: unusable BAR0", b, d, f);
        return;
    }
    if !all_dma_below_4g() {
        // SAFETY: boot single-core before `sti`.
        unsafe { SKIP_REASON = Some("DMA buffers above 4 GiB") };
        crate::kprintln!("[rtsx] 10ec:522a at {:02x}:{:02x}.{} skipped: DMA buffers above 4 GiB", b, d, f);
        return;
    }
    let Some(virt) = mmio::map(bar0, BAR0_LEN, mmio::Kind::Uncached, "rtsx") else {
        // SAFETY: boot single-core before `sti`.
        unsafe { SKIP_REASON = Some("mmio::map refused BAR0") };
        crate::kprintln!("[rtsx] 10ec:522a at {:02x}:{:02x}.{} skipped: mmio::map refused BAR0 {:#x}", b, d, f, bar0);
        return;
    };
    pci::enable(b, d, f, 0x406);
    let base = virt as u64; // c2: an mmio::map address (virtual)
    // SAFETY: boot single-core before `sti`; published by `CONTROLLER.store(..., Release)`.
    unsafe {
        BDF = (b, d, f);
        BAR0_PHYS = bar0;
        MMIO_VIRT = base;
    }
    CONTROLLER.store(true, Ordering::Release);

    let mut io = LiveIo::new(base, 50_000);
    io.wr32(BIER, 0);
    io.wr32(BIPR, 0xFFFF_FFFF);
    io.wr32(HCBCTLR, HCBCTLR_STOP_CMD);
    io.wr32(HDBCTLR, HDBCTLR_STOP_DMA);

    let bipr = io.rd32(BIPR);
    if (bipr & BIPR_SD_EXIST) == 0 {
        // A0-5: quiet empty-slot probe with zero boot delay.
        return;
    }

    let wp_off = (bipr & BIPR_SD_WRITE_PROTECT) == 0;
    let mut card_io = LiveIo::new(base, 1_000_000);
    let Ok(info) = sd_card_startup(&mut card_io, wp_off) else {
        crate::kprintln!("[rtsx] 10ec:522a at {:02x}:{:02x}.{}: card did not answer (not yet tried on real hardware)", b, d, f);
        return;
    };
    let mut multi_io = LiveIo::new(base, 1_000_000);
    let multi_ok = verify_multi_vs_single(&mut multi_io, info.sectors, info.high_capacity).unwrap_or(false);
    if !multi_ok {
        crate::kprintln!("[rtsx] multi-block DMA cross-check failed: using single-block CMD17 reads");
    }

    let mut s0 = [0u8; 512];
    let read0 = read_block_inner(base, &info, multi_ok, 0, &mut s0);
    let kind = if !read0 {
        MediaKind::EmptySlot
    } else {
        classify_sector0(&s0, crate::vfs::is_ours(&s0))
    };
    let usable = matches!(kind, MediaKind::OursAfrivfs) && wp_off && !crate::virtio::disk_read_only();
    // SAFETY: boot single-core before `sti`.
    unsafe {
        CARD = Some(info);
        KIND = kind;
        MULTI_OK = multi_ok;
    }
    USED.store(usable, Ordering::Release);
    let name = core::str::from_utf8(&info.name).unwrap_or("?").trim();
    crate::kprintln!(
        "[rtsx] 10ec:522a at {:02x}:{:02x}.{} card \"{}\": {}, {} sectors ({} MiB){}, {} (not yet tried on real hardware)",
        b,
        d,
        f,
        name,
        if info.high_capacity { "SDHC/SDXC" } else { "SDSC" },
        info.sectors,
        info.sectors / 2048,
        if wp_off { "" } else { ", write-protect switch ON" },
        match kind {
            MediaKind::OursAfrivfs if usable => "ours (AFRIVFS1): used for storage",
            MediaKind::OursAfrivfs => "ours (AFRIVFS1) but read-only: not used",
            MediaKind::Blank => "blank: not used unless claimed (claimdisk sd)",
            MediaKind::ForeignData => "holds other data (foreign filesystem): left alone",
            MediaKind::EmptySlot => "sector 0 unreadable: not used",
        }
    );
}

fn read_block_inner(base: u64, info: &CardInfo, multi_ok: bool, lba: u64, out: &mut [u8; 512]) -> bool {
    if lba >= info.sectors {
        return false;
    }
    // SAFETY: boot/shell single-core read-ahead state.
    unsafe {
        STATS.0 += 1;
        let hit = lba >= RA_AT && lba < RA_AT + RA_N as u64;
        if hit {
            let off = (lba - RA_AT) as usize * 512;
            out.copy_from_slice(&(&*addr_of!(RA))[off..off + 512]);
            STATS.3 += 1;
            return true;
        }
        if multi_ok {
            let k = RA_MAX.min((info.sectors - lba) as usize);
            if k > 1 {
                let mut io = LiveIo::new(base, 1_000_000);
                let ra = &mut *addr_of_mut!(RA);
                if read_sd_blocks(&mut io, lba, info.high_capacity, k, &mut ra[..k * 512]).is_ok() {
                    RA_AT = lba;
                    RA_N = k as u32;
                    out.copy_from_slice(&ra[..512]);
                    STATS.1 += 1;
                    return true;
                }
                MULTI_OK = false;
                RA_N = 0;
            }
        }
        STATS.2 += 1;
    }
    let mut io = LiveIo::new(base, 1_000_000);
    read_sd_single_fifo(&mut io, lba, info.high_capacity, out).is_ok()
}

pub fn has_controller() -> bool {
    CONTROLLER.load(Ordering::Acquire)
}

pub fn card_present() -> bool {
    // SAFETY: boot-initialized once before shell.
    unsafe { CARD.is_some() }
}

/// True when an RTSX SD card is claimed or carries AfriSovera's VFS.
pub fn present() -> bool {
    USED.load(Ordering::Acquire)
}

/// PCI function taken by `rtsx-sd` (for `hwscan`).
pub fn at() -> Option<(u8, u8, u8)> {
    if has_controller() {
        // SAFETY: immutable once CONTROLLER is true.
        Some(unsafe { BDF })
    } else {
        None
    }
}

pub fn capacity() -> u64 {
    // SAFETY: boot-initialized once before shell.
    unsafe { CARD.map_or(0, |c| c.sectors) }
}

/// Removable SD cards are never exposed to `lsparts` / `installdisk` (matching `sdhci::raw_info`).
pub fn raw_info() -> Option<(u64, u64)> {
    None
}

/// `claimdisk sd`: allow writes only when media is blank, write-protect is off, and not on a trial boot.
pub fn claim() -> bool {
    // SAFETY: shell single-core state.
    unsafe {
        let Some(info) = CARD else { return false };
        let trial_ro = crate::virtio::disk_read_only() || crate::trial::on_trial();
        if check_claim_allowed(KIND, USED.load(Ordering::Acquire), info.wp_off, trial_ro) == WriteGuardReason::Ok
            && KIND == MediaKind::Blank
        {
            USED.store(true, Ordering::Release);
            return true;
        }
    }
    false
}

pub fn read_sector(n: u64, out: &mut [u8; 512]) -> bool {
    if !present() {
        return false;
    }
    // SAFETY: CARD, MMIO_VIRT, MULTI_OK read in single-core shell/boot context.
    let (base, card, multi) = unsafe { (MMIO_VIRT, CARD, MULTI_OK) };
    let Some(info) = card else { return false };
    read_block_inner(base, &info, multi, n, out)
}

pub fn write_sector(n: u64, data: &[u8; 512]) -> bool {
    // SAFETY: single-core shell context.
    let (base, card, kind, multi) = unsafe { (MMIO_VIRT, CARD, KIND, MULTI_OK) };
    let Some(info) = card else {
        unsafe { WERR = true };
        return false;
    };
    let bipr_wp_off = if base != 0 {
        let mut io = LiveIo::new(base, 10_000);
        (io.rd32(BIPR) & BIPR_SD_WRITE_PROTECT) == 0
    } else {
        info.wp_off
    };
    let trial_ro = crate::virtio::disk_read_only() || crate::trial::on_trial();
    if check_write_allowed(kind, present(), info.wp_off && bipr_wp_off, trial_ro) != WriteGuardReason::Ok {
        unsafe { WERR = true };
        return false;
    }
    if n >= info.sectors {
        unsafe { WERR = true };
        return false;
    }
    let mut io = LiveIo::new(base, 1_000_000);
    let ok = if multi {
        write_sd_blocks(&mut io, n, info.high_capacity, 1, data).is_ok()
    } else {
        write_sd_single_fifo(&mut io, n, info.high_capacity, data).is_ok()
    };
    // SAFETY: update read-ahead copy and counters on shell context.
    unsafe {
        WSTATS.0 += 1;
        if multi { WSTATS.1 += 1 } else { WSTATS.2 += 1 }
        if n >= RA_AT && n < RA_AT + RA_N as u64 {
            if ok {
                let off = (n - RA_AT) as usize * 512;
                (&mut *addr_of_mut!(RA))[off..off + 512].copy_from_slice(data);
            } else {
                RA_N = 0;
            }
        }
        if !ok {
            WERR = true;
        }
    }
    ok
}

pub fn blk_flush() -> bool {
    if !present() || crate::virtio::disk_read_only() || crate::trial::on_trial() {
        return false;
    }
    // SAFETY: scalar read/clear in shell context.
    unsafe {
        let ok = !WERR;
        WERR = false;
        ok
    }
}

/// `lssd` / `rtsx`: show controller and card status cleanly.
pub fn list() {
    if !has_controller() {
        // SAFETY: boot-only static read.
        if let Some(why) = unsafe { SKIP_REASON } {
            crate::kprintln!("sd: Realtek RTS522A card reader skipped ({}; not yet tried on real hardware)", why);
        } else {
            crate::kprintln!("sd: no Realtek RTS522A PCIe card reader on PCI (not yet tried on real hardware)");
        }
        return;
    }
    // SAFETY: CONTROLLER is true so BDF/BAR0_PHYS/CARD/KIND/MULTI_OK are initialized.
    let ((b, d, f), bar0, card, kind, multi, st, ws) = unsafe { (BDF, BAR0_PHYS, CARD, KIND, MULTI_OK, STATS, WSTATS) };
    crate::kprintln!(
        "sd: Realtek RTS522A PCIe card reader {:02x}:{:02x}.{} (10ec:522a) registers {:#x} (not yet tried on real hardware)",
        b,
        d,
        f,
        bar0
    );
    let Some(info) = card else {
        crate::kprintln!("  no card in slot (quiet empty-slot probe)");
        return;
    };
    let used = present();
    crate::kprintln!(
        "  card \"{}\" {} RCA {:#06x}: {} sectors ({} MiB), {}{}",
        core::str::from_utf8(&info.name).unwrap_or("?").trim(),
        if info.high_capacity { "SDHC/SDXC" } else { "SDSC" },
        info.rca,
        info.sectors,
        info.sectors / 2048,
        if info.wp_off { "write-protect switch off" } else { "write-protect switch ON" },
        if used {
            "  <- storage"
        } else if matches!(kind, MediaKind::Blank) && info.wp_off {
            "  (blank: claimdisk sd to use it)"
        } else {
            "  (other data or write-protected: read-only to us)"
        }
    );
    crate::kprintln!(
        "  reads: {} blocks, {} by multi-block DMA CMD18 ({} commands), {} by single CMD17; multi-block {}",
        st.0,
        st.1 + st.3,
        st.1,
        st.2,
        if multi { "on" } else { "off" }
    );
    crate::kprintln!(
        "  writes: {} blocks ({} DMA, {} single FIFO)",
        ws.0,
        ws.1,
        ws.2
    );
}

pub fn command(arg: &str) {
    match arg {
        "" | "info" => list(),
        "selftest" => selftest(),
        _ => crate::kprintln!("rtsx: use 'rtsx' (or 'lssd') for status, 'rtsx selftest' for mock-MMIO verification"),
    }
}

// ------------------------------------------------------------------------------------------------
// Synthetic Mock-MMIO & Ring Self-Test (`rtsx selftest`)
// ------------------------------------------------------------------------------------------------

struct MockCard {
    sectors: [[u8; 512]; 16],
    sdhc: bool,
    wp_on: bool,
    corrupt_dma: bool,
    app_next: bool,
    rca: u16,
    cid: [u8; 16],
    csd: [u8; 16],
}

impl MockCard {
    fn new(sdhc: bool) -> Self {
        let mut sectors = [[0u8; 512]; 16];
        for (idx, sec) in sectors.iter_mut().enumerate() {
            for (j, b) in sec.iter_mut().enumerate() {
                *b = ((idx * 17 + j) & 0xFF) as u8;
            }
        }
        // CID: MID=0x27, OID="AS", PNM="AFSD1", PRV=0x10, PSN=0x12345678
        let cid = [0x27, b'A', b'S', b'A', b'F', b'S', b'D', b'1', 0x10, 0x12, 0x34, 0x56, 0x78, 0x01, 0x4A, 0x00];
        // CSD v2.0: structure=1 (bits [127:126]=01 => byte 0 = 0x40), READ_BL_LEN=9 (byte 5 = 0x59), C_SIZE=8191 (8192*1024 = 8388608 sectors = 4 GiB).
        // C_SIZE bits [69:48] correspond to byte 7[5:0], byte 8, byte 9 in R2 [127:8].
        // 8191 = 0x001FFF -> byte7=0x00, byte8=0x1F, byte9=0xFF.
        let csd_sdhc = [0x40, 0x0E, 0x00, 0x32, 0x5B, 0x59, 0x00, 0x00, 0x1F, 0xFF, 0x7F, 0x80, 0x0A, 0x40, 0x00, 0x00];
        // CSD v1.0 (SDSC): structure=0, READ_BL_LEN=9 (byte 5 low nibble=9), C_SIZE=4095, C_SIZE_MULT=0 -> 4096 * 4 * 512 = 8 MiB (16384 sectors).
        // C_SIZE [73:62]: bits in byte 6[1:0], byte 7[7:0], byte 8[7:6]. 4095 = 0xFFF -> byte6|=0x03, byte7=0xFF, byte8|=0xC0.
        let csd_sdsc = [0x00, 0x26, 0x00, 0x32, 0x5F, 0x59, 0x83, 0xFF, 0xC0, 0x00, 0x4F, 0x80, 0x0A, 0x40, 0x00, 0x00];
        Self {
            sectors,
            sdhc,
            wp_on: false,
            corrupt_dma: false,
            app_next: false,
            rca: 0x4567,
            cid,
            csd: if sdhc { csd_sdhc } else { csd_sdsc },
        }
    }
}

struct MockRtsx {
    regs: [u8; 64 * 1024],
    dma: [u8; DMA_BUF_MAX],
    haimr: u32,
    bipr: u32,
    card: MockCard,
    pending_dma_lba: u64,
    pending_dma_cnt: usize,
    pending_dma_write: bool,
}

impl MockRtsx {
    fn new(sdhc: bool) -> Self {
        let mut bipr = BIPR_SD_EXIST;
        let card = MockCard::new(sdhc);
        if card.wp_on {
            bipr |= BIPR_SD_WRITE_PROTECT;
        }
        Self {
            regs: [0; 64 * 1024],
            dma: [0; DMA_BUF_MAX],
            haimr: 0,
            bipr,
            card,
            pending_dma_lba: 0,
            pending_dma_cnt: 0,
            pending_dma_write: false,
        }
    }

    fn reg_idx(reg14: u16) -> usize {
        (0xC000 | reg14) as usize
    }

    fn exec_sd_transfer(&mut self) -> Result<(), ProtoErr> {
        let cmd0 = self.regs[REG_SD_CMD0 as usize];
        let cmd_idx = cmd0 & 0x3F;
        let arg = u32::from_be_bytes([
            self.regs[REG_SD_CMD1 as usize],
            self.regs[REG_SD_CMD2 as usize],
            self.regs[REG_SD_CMD3 as usize],
            self.regs[REG_SD_CMD4 as usize],
        ]);
        let blk_cnt = ((self.regs[REG_SD_BLOCK_CNT_H as usize] as usize) << 8)
            | (self.regs[REG_SD_BLOCK_CNT_L as usize] as usize);
        let dma_on = (self.regs[REG_DMA_CTL as usize] & 0x01) != 0;

        if self.card.app_next {
            self.card.app_next = false;
            if cmd_idx == 41 {
                let mut ocr = 0x80FF_8000u32;
                if self.card.sdhc && (arg & (1 << 30)) != 0 {
                    ocr |= 1 << 30;
                }
                let b = ocr.to_be_bytes();
                self.regs[REG_SD_CMD1 as usize..=REG_SD_CMD4 as usize].copy_from_slice(&b);
                self.regs[REG_SD_TRANSFER as usize] = SD_TRANSFER_END;
                return Ok(());
            }
        }

        match cmd_idx {
            0 => {}
            8 => {
                let r7 = (arg & 0xFFF).to_be_bytes();
                self.regs[REG_SD_CMD1 as usize..=REG_SD_CMD4 as usize].copy_from_slice(&r7);
            }
            55 => {
                self.card.app_next = true;
                let r1 = (1u32 << 5).to_be_bytes();
                self.regs[REG_SD_CMD1 as usize..=REG_SD_CMD4 as usize].copy_from_slice(&r1);
            }
            2 => {
                let base = REG_PPBUF_BASE2 as usize;
                self.regs[base..base + 16].copy_from_slice(&self.card.cid);
            }
            3 => {
                let r6 = ((self.card.rca as u32) << 16).to_be_bytes();
                self.regs[REG_SD_CMD1 as usize..=REG_SD_CMD4 as usize].copy_from_slice(&r6);
            }
            9 => {
                let base = REG_PPBUF_BASE2 as usize;
                self.regs[base..base + 16].copy_from_slice(&self.card.csd);
            }
            7 | 16 => {
                let r1 = (1u32 << 8).to_be_bytes();
                self.regs[REG_SD_CMD1 as usize..=REG_SD_CMD4 as usize].copy_from_slice(&r1);
            }
            17 | 18 => {
                let lba = if self.card.sdhc { arg as u64 } else { (arg as u64) / 512 };
                let cnt = blk_cnt.max(1).min(16);
                if lba + cnt as u64 > self.card.sectors.len() as u64 {
                    return Err(ProtoErr::Overflow);
                }
                if dma_on {
                    self.pending_dma_lba = lba;
                    self.pending_dma_cnt = cnt;
                    self.pending_dma_write = false;
                } else {
                    let base = REG_PPBUF_BASE2 as usize;
                    self.regs[base..base + 512].copy_from_slice(&self.card.sectors[lba as usize]);
                }
            }
            24 | 25 => {
                let lba = if self.card.sdhc { arg as u64 } else { (arg as u64) / 512 };
                let cnt = blk_cnt.max(1).min(16);
                if lba + cnt as u64 > self.card.sectors.len() as u64 {
                    return Err(ProtoErr::Overflow);
                }
                if dma_on {
                    self.pending_dma_lba = lba;
                    self.pending_dma_cnt = cnt;
                    self.pending_dma_write = true;
                } else {
                    let base = REG_PPBUF_BASE2 as usize;
                    self.card.sectors[lba as usize].copy_from_slice(&self.regs[base..base + 512]);
                }
            }
            _ => return Err(ProtoErr::InvalidOp),
        }
        self.regs[REG_SD_TRANSFER as usize] = SD_TRANSFER_END;
        Ok(())
    }
}

impl RtsxIo for MockRtsx {
    fn rd32(&mut self, off: u64) -> u32 {
        match off {
            HAIMR => self.haimr,
            BIPR => {
                let mut v = self.bipr;
                if self.card.wp_on {
                    v |= BIPR_SD_WRITE_PROTECT;
                } else {
                    v &= !BIPR_SD_WRITE_PROTECT;
                }
                v
            }
            _ => 0,
        }
    }

    fn wr32(&mut self, off: u64, val: u32) {
        if off == HAIMR {
            let cmd = rtsx_proto::decode_haimr(val);
            let idx = Self::reg_idx(cmd.reg14);
            if cmd.write {
                self.regs[idx] = cmd.val;
                self.haimr = val & !rtsx_proto::HAIMR_START;
            } else {
                let r = self.regs[idx];
                self.haimr = (val & !(rtsx_proto::HAIMR_START | 0xFF)) | (r as u32);
            }
        } else if off == BIPR {
            self.bipr &= !val;
        }
    }

    fn past_deadline(&self) -> bool {
        false
    }

    fn run_cmd_ring(&mut self, ring: &CmdRing) -> Result<(), ProtoErr> {
        rtsx_proto::validate_cmd_ring(ring.as_slice())?;
        for &w in ring.as_slice() {
            let Some((op, reg14, mask, val)) = rtsx_proto::decode_host_cmd(w) else {
                return Err(ProtoErr::InvalidOp);
            };
            let idx = Self::reg_idx(reg14);
            match op {
                rtsx_proto::CmdOp::WriteReg => {
                    let cur = self.regs[idx];
                    self.regs[idx] = (cur & !mask) | (val & mask);
                    if idx == REG_SD_TRANSFER as usize && (self.regs[idx] & SD_TRANSFER_START) != 0 {
                        self.exec_sd_transfer()?;
                    }
                }
                rtsx_proto::CmdOp::CheckReg => {
                    if (self.regs[idx] & mask) != val {
                        return Err(ProtoErr::TransferFailed);
                    }
                }
                rtsx_proto::CmdOp::ReadReg => {}
            }
        }
        Ok(())
    }

    fn run_dma(&mut self, read: bool, len: usize) -> Result<(), ProtoErr> {
        if len != self.pending_dma_cnt * 512 || read == self.pending_dma_write {
            return Err(ProtoErr::BadLength);
        }
        for b in 0..self.pending_dma_cnt {
            let lba = (self.pending_dma_lba as usize) + b;
            let off = b * 512;
            if read {
                self.dma[off..off + 512].copy_from_slice(&self.card.sectors[lba]);
            } else {
                self.card.sectors[lba].copy_from_slice(&self.dma[off..off + 512]);
            }
        }
        if read && self.card.corrupt_dma {
            self.dma[7] ^= 0x5A;
        }
        Ok(())
    }

    fn copy_from_dma(&self, dst: &mut [u8]) {
        dst.copy_from_slice(&self.dma[..dst.len()]);
    }

    fn copy_to_dma(&mut self, src: &[u8]) {
        self.dma[..src.len()].copy_from_slice(src);
    }
}

/// Runs 8 self-test cases over synthetic MMIO/ring/card mocks and returns exact pass/fail counts.
pub fn selftest() {
    let mut pass = 0u32;
    let total = 8u32;
    let mut step = |name: &str, ok: bool| {
        if ok {
            pass += 1;
        }
        crate::kprintln!("rtsx selftest: {}: {}", name, if ok { "ok" } else { "FAILED" });
    };

    // 1. Card init CMD0/CMD8/ACMD41/CMD2/CMD3/CMD9/CMD7 (both SDHC 4 GiB and SDSC 8 MiB)
    let mut sdhc = MockRtsx::new(true);
    let ok_sdhc = sd_card_startup(&mut sdhc, true)
        .is_ok_and(|c| c.high_capacity && c.sectors == 8_388_608 && c.rca == 0x4567 && &c.name == b"AFSD1");
    let mut sdsc = MockRtsx::new(false);
    let ok_sdsc = sd_card_startup(&mut sdsc, true)
        .is_ok_and(|c| !c.high_capacity && c.sectors == 16_384 && c.rca == 0x4567);
    let csd_bad = decode_csd(&[0xC0; 16]).is_err();
    step("card init CMD0/8/41/2/3/9/7 (SDHC + SDSC)", ok_sdhc && ok_sdsc && csd_bad);

    // 2. A0-3 first-8-block single-block FIFO vs multi-block DMA parity & mismatch fallback
    let mut parity_mock = MockRtsx::new(true);
    let parity_ok = verify_multi_vs_single(&mut parity_mock, 16, true) == Ok(true);
    parity_mock.card.corrupt_dma = true;
    let fallback_ok = verify_multi_vs_single(&mut parity_mock, 16, true) == Ok(false);
    let mut one = [0u8; 512];
    let fifo_ok = read_sd_single_fifo(&mut parity_mock, 2, true, &mut one).is_ok()
        && one == parity_mock.card.sectors[2];
    step("A0-3 single-vs-DMA parity & mismatch fallback", parity_ok && fallback_ok && fifo_ok);

    // 3. A0-2 foreign FAT/MBR write refusal
    let mut mbr = [0u8; 512];
    mbr[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    let fk = classify_sector0(&mbr, crate::vfs::is_ours(&mbr));
    let foreign_ok = fk == MediaKind::ForeignData
        && check_claim_allowed(fk, false, true, false) == WriteGuardReason::ForeignFilesystem
        && check_write_allowed(fk, true, true, false) == WriteGuardReason::ForeignFilesystem;
    step("A0-2 foreign FAT/MBR write refusal", foreign_ok);

    // 4. SD_WP hardware write-protect refusal
    let blank = [0u8; 512];
    let bk = classify_sector0(&blank, false);
    let wp_ok = check_claim_allowed(bk, false, false, false) == WriteGuardReason::HardwareWriteProtect
        && check_write_allowed(MediaKind::OursAfrivfs, true, false, false) == WriteGuardReason::HardwareWriteProtect;
    step("SD_WP hardware write-protect refusal", wp_ok);

    // 5. U4 trial read-only refusal
    let trial_ok = check_claim_allowed(bk, false, true, true) == WriteGuardReason::TrialReadOnly
        && check_write_allowed(MediaKind::OursAfrivfs, true, true, true) == WriteGuardReason::TrialReadOnly;
    step("trial read-only refusal", trial_ok);

    // 6. > 4 GiB DMA address refusal (SG descriptor + dma_addrs_below_4g)
    let sg_ok = encode_sg_desc(0x1_0000_0000, 512, true, false).is_none()
        && encode_sg_desc(0xFFFF_F000, 8192, true, false).is_none()
        && encode_sg_desc(0x0010_0000, 512, true, false).is_some()
        && !dma_addrs_below_4g([Ok(0x1_0000_0000), Ok(0x2000_0000), Ok(0x3000_0000)], [1024, 16, 8192])
        && !dma_addrs_below_4g([Err("the heap arena"), Ok(0x2000_0000), Ok(0x3000_0000)], [1024, 16, 8192])
        && dma_addrs_below_4g([Ok(0x1000_0000), Ok(0x2000_0000), Ok(0x3000_0000)], [1024, 16, 8192]);
    step("> 4 GiB DMA address refusal", sg_ok);

    // 7. Removable-media raw_info refusal + controller/at() consistency
    let rem_ok = raw_info().is_none() && (at().is_some() == has_controller());
    step("removable raw_info refusal & controller invariant", rem_ok);

    // 8. End-to-end mock write + read-back on claimed blank card
    let mut rw_mock = MockRtsx::new(true);
    rw_mock.card.sectors[0] = [0u8; 512];
    let claim_ok = check_claim_allowed(bk, false, true, false) == WriteGuardReason::Ok
        && check_write_allowed(bk, true, true, false) == WriteGuardReason::Ok;
    let mut pat = [0u8; 512];
    for (i, b) in pat.iter_mut().enumerate() {
        *b = (i as u8) ^ 0xA5;
    }
    let mut rb = [0u8; 512];
    let io_ok = claim_ok
        && write_sd_blocks(&mut rw_mock, 3, true, 1, &pat).is_ok()
        && read_sd_single_fifo(&mut rw_mock, 3, true, &mut rb).is_ok()
        && rb == pat;
    step("claimed blank mock card write + read-back", io_ok);

    crate::kprintln!("rtsx selftest: {} of {} passed (not yet tried on real hardware)", pass, total);
}
