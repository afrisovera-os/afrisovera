#![allow(dead_code)]
//! Strict W^X kernel executor for native x86-64 Nia AOT modules (Wave 18 W18-C1).
//!
//! 1. Allocates 4 KiB frames via `frame::alloc()`.
//! 2. Maps `[AOT_VA_BASE..)` with `map_kernel_aot(va, pa, true, false)` (`RW`, `NX`).
//! 3. Writes AOT machine bytes + `0xCC` trap padding into the `RW` pages.
//! 4. Remaps every page one-way with `map_kernel_aot(va, pa, false, true)` (`RX`, `!W`) and
//!    verifies `kernel_aot_flags(va) == Some((false, true))` before transferring control.
//! 5. On drop (normal return or trap), unmaps all pages via `unmap_kernel_aot` and wipes + frees
//!    every frame (zero leaked frames, zero residual executable pages).

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;
use core::ffi::c_void;

use crate::mmu::{self, AOT_VA_BASE};
use crate::nia::aot::{
    AotCtx, AotImage, TRAP_BRANCH, TRAP_CAP_OOB, TRAP_DEPTH, TRAP_DIV_ZERO, TRAP_HOST, TRAP_OK, TRAP_OOB, TRAP_POLL,
    TRAP_STACK, TRAP_UNREACHABLE,
};
use crate::nia::bc::{HostEnv, STACK_CELLS_CAP};
use crate::nia::{CAP_OOB, MEM_SIZE, OOB};
use crate::shims::frame;

struct AotPages {
    frames: Vec<(u64, usize)>,
}

impl Drop for AotPages {
    fn drop(&mut self) {
        for &(va, pa) in &self.frames {
            let _ = mmu::unmap_kernel_aot(va);
            // SAFETY: frame belongs exclusively to this transient AOT allocation and is unmapped first.
            unsafe {
                core::ptr::write_bytes(crate::mem::virt_of(pa as u64).cast::<u8>(), 0, 4096);
            }
            frame::free(pa);
        }
    }
}

struct Bridge<'a, H: HostEnv> {
    host: &'a mut H,
    err: Option<&'static str>,
}

unsafe extern "sysv64" fn poll_trampoline<H: HostEnv>(ctx: *mut AotCtx) -> u32 {
    // SAFETY: `ctx` and `user` remain alive and uniquely borrowed for the synchronous AOT call.
    let b = unsafe { &mut *((*ctx).user as *mut Bridge<'_, H>) };
    match b.host.loop_poll() {
        Ok(()) => 0,
        Err(e) => {
            b.err = Some(e);
            1
        }
    }
}

unsafe extern "sysv64" fn host_trampoline<H: HostEnv>(
    ctx: *mut AotCtx,
    fidx: u32,
    nargs: u32,
    nresults: u32,
    depth: u32,
) -> u32 {
    // SAFETY: `ctx` and `user` point to live `AotCtx` and `Bridge<H>` on the caller stack.
    let c = unsafe { &mut *ctx };
    let b = unsafe { &mut *(c.user as *mut Bridge<'_, H>) };
    let n = usize::try_from(nargs).unwrap_or(0).min(8);
    let mut res: Option<i64> = None;
    match b.host.call_host(fidx as usize, &c.host_args[..n], &mut res, depth as usize) {
        Ok(()) => {
            if nresults > 0 {
                c.host_ret = res.unwrap_or(0);
            }
            0
        }
        Err(e) => {
            b.err = Some(e);
            1
        }
    }
}

/// Execute `img` in strictly `RW -> RX` supervisor AOT memory and return exact `nia_bc` trap strings.
pub fn run<H: HostEnv>(img: &AotImage, host: &mut H) -> Result<(), &'static str> {
    if img.code.is_empty() || img.entry_offset >= img.code.len() {
        return Err("empty aot code");
    }
    let pages = img.code.len().div_ceil(4096);
    if AOT_VA_BASE + (pages as u64) * 4096 >= mmu::AOT_VA_END {
        return Err("aot window overflow");
    }

    let mut mapped = AotPages { frames: Vec::with_capacity(pages) };
    for p in 0..pages {
        let pa = frame::alloc().ok_or("out of memory for aot page")?;
        let va = AOT_VA_BASE + (p as u64) * 4096;
        if !mmu::map_kernel_aot(va, pa as u64, true, false) {
            frame::free(pa);
            return Err("aot map rw failed");
        }
        mapped.frames.push((va, pa));
        // SAFETY: `pa` is a fresh zeroed frame mapped `RW` + `NX`.
        let page_ptr = unsafe { crate::mem::virt_of(pa as u64).cast::<u8>() };
        let src_start = p * 4096;
        let src_end = (src_start + 4096).min(img.code.len());
        let copy_len = src_end - src_start;
        // SAFETY: `copy_len <= 4096` and buffers do not overlap.
        unsafe {
            core::ptr::copy_nonoverlapping(img.code.as_ptr().add(src_start), page_ptr, copy_len);
            if copy_len < 4096 {
                core::ptr::write_bytes(page_ptr.add(copy_len), 0xCC, 4096 - copy_len);
            }
        }
    }

    // One-way seal: strip WRITABLE and enable EXEC on every AOT page (`W^X` invariant verified).
    for &(va, pa) in &mapped.frames {
        if !mmu::map_kernel_aot(va, pa as u64, false, true) {
            return Err("aot wx seal failed");
        }
        if mmu::kernel_aot_flags(va) != Some((false, true)) {
            return Err("aot wx verify failed");
        }
    }

    let mut stack = vec![0i64; STACK_CELLS_CAP];
    let stack_ptr = stack.as_mut_ptr();
    // SAFETY: points one past `STACK_CELLS_CAP` allocation.
    let stack_end = unsafe { stack_ptr.add(STACK_CELLS_CAP) };
    let (mem_ptr, mem_end, mem_cap) = {
        let (m, cap) = host.mem_mut();
        (m.as_mut_ptr(), m.len().min(MEM_SIZE) as u64, cap as u64)
    };
    let globals_ptr = host.globals_mut().as_mut_ptr();
    let mut bridge = Bridge { host, err: None };
    let mut ctx = AotCtx {
        stack: stack_ptr,
        stack_end,
        globals: globals_ptr,
        mem: mem_ptr,
        mem_end,
        mem_cap,
        poll_fn: poll_trampoline::<H>,
        host_fn: host_trampoline::<H>,
        user: (&mut bridge as *mut Bridge<'_, H>).cast::<c_void>(),
        ticks: 0,
        depth: 0,
        _pad: 0,
        host_args: [0i64; 8],
        host_ret: 0,
        entry_rsp: 0,
    };

    let entry_addr = AOT_VA_BASE + img.entry_offset as u64;
    // SAFETY: `entry_addr` is within mapped `RX` AOT pages, System V x86-64 ABI, `ctx` lives until return.
    let rc = unsafe {
        let entry: unsafe extern "sysv64" fn(*mut AotCtx) -> u32 = core::mem::transmute(entry_addr);
        entry(&mut ctx as *mut AotCtx)
    };
    bridge.host.note_depth(0);
    if rc == TRAP_OK {
        return Ok(());
    }
    if let Some(err) = bridge.err {
        return Err(err);
    }
    Err(match rc {
        TRAP_OOB => OOB,
        TRAP_CAP_OOB => CAP_OOB,
        TRAP_DIV_ZERO => "div by zero",
        TRAP_POLL => "stopped",
        TRAP_UNREACHABLE => "unreachable",
        TRAP_STACK => "value stack overflow or underflow",
        TRAP_DEPTH => "call depth limit (16 functions deep)",
        TRAP_HOST => "host call trapped",
        TRAP_BRANCH => "bytecode branch trap",
        _ => "aot runtime trap",
    })
}
