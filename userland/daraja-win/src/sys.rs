//! Mansa system call wrappers for `daraja-win` (AFR-0001 4.1, 7.6, 7.7, 7.8).
//! Written from AfriSovera AFR-0001 specification (clean-room).

use core::arch::asm;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Errno(pub i64);

pub type R = Result<u64, Errno>;

pub const FPROC: u64 = 0;
pub const CHAN: u64 = 1;
pub const TIME: u64 = 3;

pub const PROT_R: u64 = 1;
pub const PROT_RW: u64 = 3;
pub const PROT_RX: u64 = 5;

pub const SIG_READABLE: u64 = 1;
pub const SIG_PEER_CLOSED: u64 = 4;

#[inline(always)]
fn call(n: u64, a: [u64; 6]) -> u64 {
    let r: u64;
    // SAFETY: Mansa int 0x80 system call gate; kernel reads rax and 6 arg regs and checks all user pointers.
    unsafe {
        asm!(
            "int 0x80",
            inlateout("rax") n => r,
            in("rdi") a[0], in("rsi") a[1], in("rdx") a[2], in("rcx") a[3], in("r8") a[4], in("r9") a[5],
            options(nostack)
        );
    }
    r
}

fn v1(r: u64) -> R {
    let s = r as i64;
    if (-4095..=-1).contains(&s) {
        Err(Errno(s))
    } else {
        Ok(r)
    }
}

pub fn exit(code: u64) -> ! {
    call(0, [code, 0, 0, 0, 0, 0]);
    loop {}
}

pub fn putc(c: u8) {
    call(11, [c as u64, 0, 0, 0, 0, 0]);
}

pub fn sleep_ms(ms: u64) {
    call(15, [ms, 0, 0, 0, 0, 0]);
}

/// Call 78 `time_now`: `(seconds, nanoseconds, flags)` from TIME handle 3 (AFR-0001 7.6, 7.7).
pub fn time_now() -> Result<(u64, u32, u32), Errno> {
    let mut out = [0u8; 16];
    v1(call(78, [TIME, out.as_mut_ptr() as u64, 0, 0, 0, 0]))?;
    let sec = u64::from_le_bytes([out[0], out[1], out[2], out[3], out[4], out[5], out[6], out[7]]);
    let ns = u32::from_le_bytes([out[8], out[9], out[10], out[11]]);
    let flags = u32::from_le_bytes([out[12], out[13], out[14], out[15]]);
    Ok((sec, ns, flags))
}

/// Call 79 `clock_monotonic`: nanoseconds since boot, rounded down to whole microseconds.
pub fn clock_monotonic() -> u64 {
    call(79, [0; 6])
}

pub fn vmo_create(size: u64) -> R {
    v1(call(32, [size, 0, 0, 0, 0, 0]))
}

pub fn vmo_map(h: u64, len: u64) -> R {
    v1(call(33, [h, 0, len, 3, 0, 0]))
}

pub fn channel_write(buf: &[u8]) -> R {
    v1(call(17, [CHAN, buf.as_ptr() as u64, buf.len() as u64, 0, 0, 0]))
}

pub fn channel_read(buf: &mut [u8]) -> R {
    v1(call(18, [CHAN, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0]))
}

pub fn wait_one() -> R {
    v1(call(24, [CHAN, SIG_READABLE | SIG_PEER_CLOSED, u64::MAX, 0, 0, 0]))
}

pub fn fproc_map(addr: u64, len: u64, prot: u64) -> R {
    v1(call(49, [FPROC, addr, len, prot, 0, 0]))
}

pub fn fproc_unmap(addr: u64, len: u64) -> R {
    v1(call(50, [FPROC, addr, len, 0, 0, 0]))
}

pub fn fproc_read(faddr: u64, buf: &mut [u8]) -> R {
    v1(call(51, [FPROC, faddr, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0]))
}

pub fn fproc_write(faddr: u64, buf: &[u8]) -> R {
    v1(call(52, [FPROC, faddr, buf.as_ptr() as u64, buf.len() as u64, 0, 0]))
}

pub fn fproc_start(rip: u64, rsp: u64) -> R {
    v1(call(53, [FPROC, rip, rsp, 0, 0, 0]))
}

/// which: 0 FS, 1 GS.
pub fn fproc_set_tls(which: u64, value: u64) -> R {
    v1(call(54, [FPROC, which, value, 0, 0, 0]))
}

pub fn fproc_kill(code: u64) -> R {
    v1(call(55, [FPROC, code, 0, 0, 0, 0]))
}

pub fn fproc_protect(addr: u64, len: u64, prot: u64) -> R {
    v1(call(56, [FPROC, addr, len, prot, 0, 0]))
}
