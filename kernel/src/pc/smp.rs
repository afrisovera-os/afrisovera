//! Multi-core x86-64 SMP bring-up and AP worker pool (`W18-A1..A2`).
//!
//! Core 1 wakes first via ACPI MADT INIT/STARTUP IPIs and completes the Stage-2
//! 20-job, 2-thread, 3-SGI, and IPC round-trip verification (`smp` suite parity),
//! then transitions cleanly into the shared lock-free work-stealing pool. Any
//! additional MADT application processors (up to `MAX_APS = 15`, 16 cores total)
//! wake sequentially onto dynamically allocated 16 KiB frame-backed stacks (`0` KiB
//! idle overhead on `-smp 1`, `-32 KiB .bss` saved vs static AP stacks).

use crate::acpi::MAX_APS;
use crate::cpu::{self, TrapFrame};
use core::arch::global_asm;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// Inter-processor interrupt vector (shared wakeup, TLB shootdown, and Core 1 demo).
pub const IPI_VECTOR: u64 = 0x40;

/// Free 4 KiB page below 1 MiB for real-mode trampoline (from UEFI memory map), or 0.
/// `page - 0x1000` holds the < 4 GiB copy of the initial top-level page table.
pub static LOW_PAGE: AtomicU64 = AtomicU64::new(0);
pub static LOW_PAGE_BS: AtomicU64 = AtomicU64::new(0);

static BSP_ID: AtomicU32 = AtomicU32::new(0);
static UP: AtomicBool = AtomicBool::new(false);
static AP_ID: AtomicU32 = AtomicU32::new(u32::MAX);
static APS_ONLINE: AtomicU32 = AtomicU32::new(0);
static BOOT_AP_IDX: AtomicU32 = AtomicU32::new(0);
static CORE1_TB_TOP: AtomicU64 = AtomicU64::new(0);

static AP_IDS: [AtomicU32; MAX_APS] = [const { AtomicU32::new(u32::MAX) }; MAX_APS];
static AP_READY: [AtomicBool; MAX_APS] = [const { AtomicBool::new(false) }; MAX_APS];
static AP_TICKS: [AtomicU64; MAX_APS] = [const { AtomicU64::new(0) }; MAX_APS];
static AP_JOBS: [AtomicU64; MAX_APS] = [const { AtomicU64::new(0) }; MAX_APS];

const N_JOBS: u32 = 20;
static JOB_PUSHED: AtomicU32 = AtomicU32::new(0);
static JOB_TAKEN: AtomicU32 = AtomicU32::new(0);
static JOBS_DONE: AtomicU32 = AtomicU32::new(0);
static JOB_SUM: AtomicU64 = AtomicU64::new(0);
static SHUTDOWN: AtomicBool = AtomicBool::new(false);
static REPORTED: AtomicBool = AtomicBool::new(false);
static CORE1_READY: AtomicBool = AtomicBool::new(false);
static THREAD_A_DONE: AtomicBool = AtomicBool::new(false);
static THREAD_B_DONE: AtomicBool = AtomicBool::new(false);
static CORE1_DEMO_DONE: AtomicBool = AtomicBool::new(false);
static IPIS: AtomicU32 = AtomicU32::new(0);
static MAIL: AtomicU64 = AtomicU64::new(0);
static REPLY: AtomicU64 = AtomicU64::new(0);

static PAR_ACTIVE: AtomicBool = AtomicBool::new(false);
static PAR_SEED: AtomicU64 = AtomicU64::new(0);
static PAR_TOTAL: AtomicU32 = AtomicU32::new(0);
static PAR_NEXT: AtomicU32 = AtomicU32::new(0);
static PAR_DONE: AtomicU32 = AtomicU32::new(0);
static PAR_ACCUM: AtomicU64 = AtomicU64::new(0);

global_asm!(
    r#"
.global ap_tramp
.global ap_tramp_end
.global ap_gdt
.global ap_gdtptr
.global ap_pm32
.global ap_lm64
.global ap_far32
.global ap_far64
.global ap_cr3
.global ap_stack
.global ap_entry
.code16
ap_tramp:
    cli
    mov %cs, %ax
    mov %ax, %ds
    xor %ebx, %ebx
    mov %cs, %bx
    shl $4, %ebx
    lgdtl (ap_gdtptr - ap_tramp)
    mov %cr0, %eax
    or $1, %eax
    mov %eax, %cr0
    ljmpl *(ap_far32 - ap_tramp)
.code32
ap_pm32:
    mov $0x10, %ax
    mov %ax, %ds
    mov %ax, %es
    mov %ax, %ss
    mov %cr4, %eax
    or $0x20, %eax
    mov %eax, %cr4
    mov (ap_cr3 - ap_tramp)(%ebx), %eax
    mov %eax, %cr3
    mov $0xC0000080, %ecx
    rdmsr
    or $0x100, %eax
    wrmsr
    mov %cr0, %eax
    or $0x80000000, %eax
    mov %eax, %cr0
    ljmpl *(ap_far64 - ap_tramp)(%ebx)
.code64
ap_lm64:
    mov %ebx, %ebx
    mov (ap_stack - ap_tramp)(%rbx), %rsp
    mov (ap_entry - ap_tramp)(%rbx), %rax
    jmp *%rax
.balign 8
ap_gdt:
    .quad 0
    .quad 0x00CF9A000000FFFF
    .quad 0x00CF92000000FFFF
    .quad 0x00AF9A000000FFFF
ap_gdtptr:
    .word 31
    .long 0
ap_far32:
    .long 0
    .word 0x08
ap_far64:
    .long 0
    .word 0x18
ap_cr3:
    .long 0
.balign 8
ap_stack:
    .quad 0
ap_entry:
    .quad 0
ap_tramp_end:
.text
"#,
    options(att_syntax)
);

extern "C" {
    static ap_tramp: u8;
    static ap_tramp_end: u8;
    static ap_gdt: u8;
    static ap_gdtptr: u8;
    static ap_pm32: u8;
    static ap_lm64: u8;
    static ap_far32: u8;
    static ap_far64: u8;
    static ap_cr3: u8;
    static ap_stack: u8;
    static ap_entry: u8;
}

fn off(label: &u8) -> u64 {
    // SAFETY: only addresses are taken.
    label as *const u8 as u64 - unsafe { &ap_tramp } as *const u8 as u64
}

fn alloc_stack_top_pa() -> Option<(u64, usize)> {
    let pa = crate::frame::alloc_run(4, 4096)?;
    let mut last_va = 0usize;
    for k in 0..4 {
        last_va = crate::frame::to_heap(pa + k * 4096);
    }
    Some(((last_va + 4096) as u64, pa))
}

fn free_stack_frames(pa: usize) {
    for k in 0..4 {
        crate::frame::free(pa + k * 4096);
    }
}

fn alloc_stack_top() -> Option<u64> {
    alloc_stack_top_pa().map(|(top, _)| top)
}

fn patch_target(page: u64, stack_top: u64, entry: u64) {
    // SAFETY: `page` is the free real-mode trampoline page; called sequentially before INIT/SIPI.
    unsafe {
        let put64 = |at: u64, v: u64| core::ptr::write_unaligned((page + at) as *mut u64, v);
        put64(off(&ap_stack), stack_top - 8);
        put64(off(&ap_entry), entry);
    }
}

fn ap_index_here() -> usize {
    let id = cpu::lapic_id();
    for i in 0..MAX_APS {
        if (AP_READY[i].load(Ordering::Acquire) || (i == 0 && UP.load(Ordering::Acquire)))
            && AP_IDS[i].load(Ordering::Acquire) == id
        {
            return i;
        }
    }
    0
}

/// True when executing on Core 1 (once brought up).
pub fn on_core1() -> bool {
    UP.load(Ordering::Relaxed) && cpu::lapic_id() == AP_ID.load(Ordering::Relaxed)
}

/// True when executing on any woken AP core.
pub fn on_ap() -> bool {
    UP.load(Ordering::Relaxed) && cpu::lapic_id() != BSP_ID.load(Ordering::Relaxed)
}

/// Core 0: wake all available MADT APs sequentially, preserving Core 1's demo sequence first.
pub fn bring_up() {
    let me = cpu::lapic_id();
    BSP_ID.store(me, Ordering::Release);

    let page = match LOW_PAGE.load(Ordering::Relaxed) {
        0 => LOW_PAGE_BS.load(Ordering::Relaxed),
        p => p,
    };
    if page == 0 {
        crate::kprintln!("[pc] SMP: no free page below 1 MiB for the start-up code; running single-core");
        return;
    }

    let (aps, n_aps) = crate::acpi::other_cores(me);
    if n_aps == 0 {
        crate::kprintln!("[pc] SMP: the ACPI MADT lists one core; running single-core");
        return;
    }

    let Some((s0, s0_pa)) = alloc_stack_top_pa() else {
        crate::kprintln!("[pc] SMP: out of frames for core 1 stack; running single-core");
        return;
    };
    let Some(stb) = alloc_stack_top() else {
        free_stack_frames(s0_pa);
        crate::kprintln!("[pc] SMP: out of frames for core 1 thread stack; running single-core");
        return;
    };
    CORE1_TB_TOP.store(stb, Ordering::Release);

    // SAFETY: `page` and `page - 0x1000` are free conventional RAM below 1 MiB, mapped 1:1.
    unsafe {
        let src = &ap_tramp as *const u8;
        let len = &ap_tramp_end as *const u8 as usize - src as usize;
        core::ptr::copy_nonoverlapping(src, page as *mut u8, len);
        let put32 = |at: u64, v: u64| core::ptr::write_unaligned((page + at) as *mut u32, v as u32);
        put32(off(&ap_gdtptr) + 2, page + off(&ap_gdt));
        put32(off(&ap_far32), page + off(&ap_pm32));
        put32(off(&ap_far64), page + off(&ap_lm64));
        let low = page - 0x1000;
        core::ptr::copy_nonoverlapping(crate::mmu::root() as *const u8, low as *mut u8, 4096);
        put32(off(&ap_cr3), low);
    }
    patch_target(page, s0, ap_main as usize as u64);

    cpu::send_init_sipi(page, aps[0]);
    let stuck = cpu::ICR_STUCK.load(Ordering::Relaxed);
    if stuck != 0 {
        crate::kprintln!("[pc] SMP: {} start-up IPI(s) were still pending after 10 ms", stuck);
    }
    let t0 = crate::timer::cycles();
    let hz = crate::timer::hz().max(1);
    while !UP.load(Ordering::Acquire) && crate::timer::cycles().saturating_sub(t0) < hz / 5 {
        core::hint::spin_loop();
    }
    if !UP.load(Ordering::Acquire) {
        crate::kprintln!("[pc] SMP: no second core answered the STARTUP IPI (a 1-core machine); running single-core");
        return;
    }
    crate::kprintln!("[pc] SMP: 2 cores online (boot core + core 1, woken by INIT/STARTUP IPIs)");
    crate::kprintln!("[pc] SMP: core 1 has local-APIC id {} (recorded by core 1)", AP_ID.load(Ordering::Relaxed));

    for _ in 0..N_JOBS {
        JOB_PUSHED.fetch_add(1, Ordering::Release);
    }
    let t0 = crate::timer::cycles();
    while JOBS_DONE.load(Ordering::Acquire) < N_JOBS && crate::timer::cycles().saturating_sub(t0) < hz * 2 {
        core::hint::spin_loop();
    }
    SHUTDOWN.store(true, Ordering::Release);
    let (done, sum) = (JOBS_DONE.load(Ordering::Acquire), JOB_SUM.load(Ordering::Acquire));
    if done == N_JOBS {
        crate::kprintln!("[pc] SMP: core 1 completed {} jobs in parallel (checksum {})", done, sum);
    } else {
        crate::kprintln!("[pc] SMP: core 1 completed {} of {} jobs (timed out)", done, N_JOBS);
    }
    REPORTED.store(true, Ordering::Release);

    let t0 = crate::timer::cycles();
    while !CORE1_READY.load(Ordering::Acquire) && crate::timer::cycles().saturating_sub(t0) < hz * 2 {
        core::hint::spin_loop();
    }
    if !CORE1_READY.load(Ordering::Acquire) {
        crate::kprintln!("[pc] SMP: core 1's scheduler never reported ready");
        return;
    }
    let ap0 = AP_ID.load(Ordering::Relaxed);
    for _ in 0..3 {
        let before = IPIS.load(Ordering::Acquire);
        cpu::send_ipi(ap0, IPI_VECTOR);
        crate::kprintln!("[pc] SMP: sent an IPI to core 1");
        let t0 = crate::timer::cycles();
        while IPIS.load(Ordering::Acquire) == before && crate::timer::cycles().saturating_sub(t0) < hz / 10 {
            core::hint::spin_loop();
        }
    }
    for msg in [100u64, 300] {
        REPLY.store(0, Ordering::Release);
        MAIL.store(msg, Ordering::Release);
        cpu::send_ipi(ap0, IPI_VECTOR);
        crate::kprintln!("[pc] SMP: sent IPC msg {} to core 1", msg);
        let t0 = crate::timer::cycles();
        while REPLY.load(Ordering::Acquire) == 0 && crate::timer::cycles().saturating_sub(t0) < hz / 5 {
            core::hint::spin_loop();
        }
        let r = REPLY.load(Ordering::Acquire);
        if r >> 32 == msg {
            crate::kprintln!("[pc] SMP: core 1 acked IPC msg {} -> result {}", msg, r & 0xFFFF_FFFF);
        } else {
            crate::kprintln!("[pc] SMP: core 1 did not answer IPC msg {}", msg);
        }
    }
    let t0 = crate::timer::cycles();
    while !(THREAD_A_DONE.load(Ordering::Acquire) && THREAD_B_DONE.load(Ordering::Acquire))
        && crate::timer::cycles().saturating_sub(t0) < hz / 2
    {
        core::hint::spin_loop();
    }
    CORE1_DEMO_DONE.store(true, Ordering::Release);
    cpu::send_ipi(ap0, IPI_VECTOR);

    // Bring up remaining MADT AP cores sequentially into the worker pool.
    for idx in 1..n_aps {
        let Some(stack_top) = alloc_stack_top() else {
            crate::kprintln!("[pc] SMP: out of frames waking core {}; stopping at {} core(s)", idx + 1, cores_running());
            break;
        };
        AP_READY[idx].store(false, Ordering::Release);
        BOOT_AP_IDX.store(idx as u32, Ordering::Release);
        patch_target(page, stack_top, ap_worker_entry as usize as u64);
        cpu::send_init_sipi(page, aps[idx]);
        let t0 = crate::timer::cycles();
        while !AP_READY[idx].load(Ordering::Acquire) && crate::timer::cycles().saturating_sub(t0) < hz / 5 {
            core::hint::spin_loop();
        }
        if AP_READY[idx].load(Ordering::Acquire) {
            APS_ONLINE.store((idx + 1) as u32, Ordering::Release);
            crate::kprintln!(
                "[core {}] online (local APIC id {}, own stack, worker ready)",
                idx + 1,
                AP_IDS[idx].load(Ordering::Acquire)
            );
        } else {
            break;
        }
    }
    if APS_ONLINE.load(Ordering::Acquire) > 1 {
        crate::kprintln!(
            "[pc] SMP: {} cores online (boot core + {} AP workers ready)",
            cores_running(),
            APS_ONLINE.load(Ordering::Acquire)
        );
    }
}

fn ap_init_common() {
    cpu::load_gdt_ap();
    if crate::mmu::nx() {
        crate::mmu::nx_here();
    }
    // SAFETY: both CR3 tables map the kernel identically.
    unsafe { core::arch::asm!("mov cr3, {}", in(reg) crate::mmu::root(), options(nostack)) };
    crate::mmu::pat_init();
    cpu::lapic_enable_here();
}

extern "sysv64" fn ap_main() -> ! {
    ap_init_common();
    let id = cpu::lapic_id();
    AP_IDS[0].store(id, Ordering::Release);
    AP_READY[0].store(true, Ordering::Release);
    AP_ID.store(id, Ordering::Relaxed);
    APS_ONLINE.store(1, Ordering::Release);
    UP.store(true, Ordering::Release);
    crate::kprintln!("[core 1] online (local APIC id {}, own stack, the kernel's page tables)", id);

    loop {
        let taken = JOB_TAKEN.load(Ordering::Acquire);
        if taken < JOB_PUSHED.load(Ordering::Acquire) {
            if JOB_TAKEN.compare_exchange(taken, taken + 1, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                let n = taken as u64 + 1;
                JOB_SUM.fetch_add(n * n + n, Ordering::AcqRel);
                JOBS_DONE.fetch_add(1, Ordering::Release);
            }
        } else if SHUTDOWN.load(Ordering::Acquire) {
            break;
        } else {
            core::hint::spin_loop();
        }
    }
    while !REPORTED.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }

    // SAFETY: core 1 only; core 0 never touches THREADS.
    unsafe {
        let top = CORE1_TB_TOP.load(Ordering::Acquire);
        let mut f: TrapFrame = core::mem::zeroed();
        f.rip = thread_b as usize as u64;
        f.cs = cpu::KERNEL_CS as u64;
        f.rflags = 0x202;
        f.rsp = top - 8;
        f.ss = 0x10;
        THREADS[1] = f;
        CUR = 0;
    }
    cpu::lapic_timer_start(0x2_0000);
    crate::kprintln!("[core 1] scheduler up: 2 threads under per-core timer IRQ");
    CORE1_READY.store(true, Ordering::Release);
    cpu::sti();
    thread_a()
}

extern "sysv64" fn ap_worker_entry() -> ! {
    ap_init_common();
    let idx = (BOOT_AP_IDX.load(Ordering::Acquire) as usize).min(MAX_APS - 1);
    let id = cpu::lapic_id();
    AP_IDS[idx].store(id, Ordering::Release);
    AP_READY[idx].store(true, Ordering::Release);
    cpu::lapic_timer_start(0x2_0000);
    cpu::sti();
    ap_worker_loop(idx)
}

static mut THREADS: [TrapFrame; 2] = [unsafe { core::mem::zeroed() }; 2];
static mut CUR: usize = 0;

fn thread_a() -> ! {
    for n in 1..=3 {
        crate::kprintln!("[core 1] thread A tick {}", n);
        cpu::hlt();
    }
    THREAD_A_DONE.store(true, Ordering::Release);
    while !(THREAD_B_DONE.load(Ordering::Acquire) && CORE1_DEMO_DONE.load(Ordering::Acquire)) {
        cpu::hlt();
    }
    ap_worker_loop(0)
}

extern "sysv64" fn thread_b() -> ! {
    for n in 1..=3 {
        crate::kprintln!("[core 1] thread B tick {}", n);
        cpu::hlt();
    }
    THREAD_B_DONE.store(true, Ordering::Release);
    while !(THREAD_A_DONE.load(Ordering::Acquire) && CORE1_DEMO_DONE.load(Ordering::Acquire)) {
        cpu::hlt();
    }
    ap_worker_loop(0)
}

fn mix64_chunk(c: u32, seed: u64) -> u64 {
    let mut z = seed ^ (c as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for _ in 0..4096 {
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
    }
    z
}

fn drain_parallel_one(ap_idx: Option<usize>) -> bool {
    if !PAR_ACTIVE.load(Ordering::Acquire) {
        return false;
    }
    let total = PAR_TOTAL.load(Ordering::Acquire);
    let c = PAR_NEXT.fetch_add(1, Ordering::AcqRel);
    if c >= total {
        return false;
    }
    let val = mix64_chunk(c, PAR_SEED.load(Ordering::Acquire));
    PAR_ACCUM.fetch_xor(val, Ordering::AcqRel);
    if let Some(i) = ap_idx {
        AP_JOBS[i].fetch_add(1, Ordering::Relaxed);
    }
    PAR_DONE.fetch_add(1, Ordering::Release);
    true
}

fn ap_worker_loop(idx: usize) -> ! {
    loop {
        while drain_parallel_one(Some(idx)) {}
        cpu::hlt();
    }
}

/// AP local-APIC timer handler: finishes Core 1's 2-thread demo then counts AP ticks.
pub fn ap_tick(f: &mut TrapFrame) {
    let idx = ap_index_here();
    AP_TICKS[idx].fetch_add(1, Ordering::Relaxed);
    if idx == 0 && !(THREAD_A_DONE.load(Ordering::Acquire) && THREAD_B_DONE.load(Ordering::Acquire)) {
        // SAFETY: core 1 only, in its timer interrupt during the startup demo.
        unsafe {
            THREADS[CUR] = *f;
            CUR ^= 1;
            *f = THREADS[CUR];
        }
    }
}

/// Legacy alias for callers naming Core 1's timer tick.
#[allow(dead_code)]
pub fn core1_tick(f: &mut TrapFrame) {
    ap_tick(f);
}

static FLUSH_ASKED: AtomicU32 = AtomicU32::new(0);
static FLUSH_DONE: AtomicU32 = AtomicU32::new(0);
static FLUSH_PENDING_MASK: AtomicU32 = AtomicU32::new(0);

/// True when all online APs can safely handle TLB shootdowns.
pub fn can_flush_others() -> bool {
    !UP.load(Ordering::Acquire) || (CORE1_READY.load(Ordering::Acquire) && !on_ap())
}

/// Ask all woken APs to drain WC buffers, write back caches, and reload CR3.
pub fn flush_others() -> bool {
    if !UP.load(Ordering::Acquire) {
        return true;
    }
    if !can_flush_others() {
        return false;
    }
    let n = (APS_ONLINE.load(Ordering::Acquire) as usize).clamp(1, MAX_APS);
    let mask = ((1u64 << n) - 1) as u32;
    FLUSH_PENDING_MASK.store(mask, Ordering::Release);
    FLUSH_ASKED.fetch_add(1, Ordering::AcqRel);
    for i in 0..n {
        if AP_READY[i].load(Ordering::Acquire) || i == 0 {
            let apic = AP_IDS[i].load(Ordering::Acquire);
            if apic != u32::MAX {
                cpu::send_ipi(apic, IPI_VECTOR);
            }
        }
    }
    let (t0, hz) = (crate::timer::cycles(), crate::timer::hz().max(1));
    while FLUSH_PENDING_MASK.load(Ordering::Acquire) != 0 && crate::timer::cycles().saturating_sub(t0) < hz / 5 {
        core::hint::spin_loop();
    }
    if FLUSH_PENDING_MASK.load(Ordering::Acquire) == 0 {
        FLUSH_DONE.fetch_add(1, Ordering::AcqRel);
        true
    } else {
        false
    }
}

/// Total CPU cores running now (BSP + all woken APs).
pub fn cores_running() -> u64 {
    1 + APS_ONLINE.load(Ordering::Acquire) as u64
}

/// Completed cross-core TLB/WC shootdown barriers.
pub fn flushes_done() -> u32 {
    FLUSH_DONE.load(Ordering::Acquire)
}

/// Inter-processor interrupt handler on each woken AP.
pub fn ipi() {
    let idx = ap_index_here();
    let bit = 1u32 << idx;
    if FLUSH_PENDING_MASK.load(Ordering::Acquire) & bit != 0 {
        // SAFETY: drain WC buffers, write back caches, reload CR3.
        unsafe { core::arch::asm!("sfence", "wbinvd", "mov {t}, cr3", "mov cr3, {t}", t = out(reg) _, options(nostack)) };
        FLUSH_PENDING_MASK.fetch_and(!bit, Ordering::AcqRel);
        if idx != 0 || (CORE1_DEMO_DONE.load(Ordering::Acquire) && MAIL.load(Ordering::Acquire) == 0) {
            return;
        }
    }
    if idx != 0 {
        return;
    }
    if CORE1_DEMO_DONE.load(Ordering::Acquire) && MAIL.load(Ordering::Acquire) == 0 {
        return;
    }
    let n = IPIS.load(Ordering::Relaxed) + 1;
    let msg = MAIL.swap(0, Ordering::AcqRel);
    if msg != 0 {
        let result = msg * 2;
        crate::kprintln!("[core 1] IPC msg {} from core 0 -> result {}", msg, result);
        REPLY.store(msg << 32 | result, Ordering::Release);
    } else {
        crate::kprintln!("[core 1] SGI from core 0 ({}): an x86 IPI, vector {:#x}", n, IPI_VECTOR);
    }
    IPIS.store(n, Ordering::Release);
}

/// Execute `chunks` CPU-bound mix64 tasks across BSP and all online APs, verifying against single-core reference.
pub fn parallel_mix64_bench(chunks: u32) -> (u64, u64, u64) {
    if chunks == 0 {
        return (0, 0, 0);
    }
    let seed = 0x517c_c1b7_2722_0a95u64;
    let n_aps = (APS_ONLINE.load(Ordering::Acquire) as usize).min(MAX_APS);
    let mut ap_before = 0u64;
    for i in 0..n_aps {
        ap_before += AP_JOBS[i].load(Ordering::Acquire);
    }

    PAR_SEED.store(seed, Ordering::Release);
    PAR_TOTAL.store(chunks, Ordering::Release);
    PAR_NEXT.store(0, Ordering::Release);
    PAR_ACCUM.store(0, Ordering::Release);
    PAR_DONE.store(0, Ordering::Release);
    PAR_ACTIVE.store(true, Ordering::Release);

    for i in 0..n_aps {
        if AP_READY[i].load(Ordering::Acquire) {
            let apic = AP_IDS[i].load(Ordering::Acquire);
            if apic != u32::MAX {
                cpu::send_ipi(apic, IPI_VECTOR);
            }
        }
    }

    // Give APs a brief head start so QEMU TCG multi-core workers claim work alongside BSP.
    if n_aps > 0 {
        crate::timer::busywait_ms(2);
    }
    while drain_parallel_one(None) {}
    while PAR_DONE.load(Ordering::Acquire) < chunks {
        core::hint::spin_loop();
    }
    PAR_ACTIVE.store(false, Ordering::Release);

    let got = PAR_ACCUM.load(Ordering::Acquire);
    let expected = (0..chunks).fold(0u64, |acc, c| acc ^ mix64_chunk(c, seed));
    let mut ap_after = 0u64;
    for i in 0..n_aps {
        ap_after += AP_JOBS[i].load(Ordering::Acquire);
    }
    (got, expected, ap_after.saturating_sub(ap_before))
}

/// Shell command: `smp [status|bench]`.
pub fn cmd(args: &str) {
    let sub = args.trim();
    if sub == "bench" {
        let chunks = 64u32;
        let t0 = crate::timer::cycles();
        let (got, expected, ap_jobs) = parallel_mix64_bench(chunks);
        let us = crate::timer::cycles().saturating_sub(t0) * 1_000_000 / crate::timer::hz().max(1);
        let n_aps = (APS_ONLINE.load(Ordering::Acquire) as usize).min(MAX_APS);
        for i in 0..n_aps {
            crate::kprintln!(
                "[smp] worker AP{}: apic={} total_jobs={} ticks={}",
                i + 1,
                AP_IDS[i].load(Ordering::Acquire),
                AP_JOBS[i].load(Ordering::Acquire),
                AP_TICKS[i].load(Ordering::Acquire)
            );
        }
        crate::kprintln!(
            "[smp] bench: cores={} chunks={} ap_jobs={} time_us={} PARALLEL_CHECKSUM_OK={}",
            cores_running(),
            chunks,
            ap_jobs,
            us,
            if got == expected { 1 } else { 0 }
        );
        return;
    }
    let n_aps = (APS_ONLINE.load(Ordering::Acquire) as usize).min(MAX_APS);
    crate::kprintln!(
        "[smp] cores={} (BSP apic={}, APs online={}, flushes={})",
        cores_running(),
        BSP_ID.load(Ordering::Acquire),
        n_aps,
        flushes_done()
    );
    for i in 0..n_aps {
        crate::kprintln!(
            "[smp] AP{}: apic={} ready={} jobs={} ticks={}",
            i + 1,
            AP_IDS[i].load(Ordering::Acquire),
            AP_READY[i].load(Ordering::Acquire),
            AP_JOBS[i].load(Ordering::Acquire),
            AP_TICKS[i].load(Ordering::Acquire)
        );
    }
}
