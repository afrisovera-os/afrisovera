//! Bare-metal `daraja-mac` runtime bridge (`x86_64-unknown-none`).
//! Loads Mach-O / Universal Fat binaries via `afri-macho`, enforces strict W^X, installs sealed `PROT_RX`
//! `libSystem.B.dylib` trampolines, traps unmediated `syscall`, and serves POSIX/BSD calls via Mansa channels.

use crate::sys;
use core::arch::global_asm;
use daraja_mac::{
    afri_macho, bundle, calls, cpio, crt, env, fs, ENV_LEN, ENV_VA, MACHO_AREA, STACK_LEN, STACK_TOP,
    STUB_CODE_MAX, STUB_DATA_ERRNO, STUB_DATA_GUARD, STUB_DATA_STDERRP, STUB_DATA_STDINP,
    STUB_DATA_STDOUTP, STUB_DATA_VA, STUB_DYLIB_RANGE,
};

const PAGE: u64 = 4096;
const BUNDLE_AT: u64 = 0x100_4000_0000;

global_asm!(
    r#"
.section .text.entry,"ax"
.global _start
_start:
    and rsp, -16
    call rust_main
1:
    hlt
    jmp 1b
"#
);

fn puts(s: &[u8]) {
    for &b in s {
        sys::putc(b);
    }
}

fn dec(mut v: u64) {
    let mut d = [0u8; 20];
    let mut n = 0usize;
    if v == 0 {
        sys::putc(b'0');
        return;
    }
    while v > 0 {
        d[n] = b'0' + (v % 10) as u8;
        n += 1;
        v /= 10;
    }
    while n > 0 {
        n -= 1;
        sys::putc(d[n]);
    }
}

fn fail(msg: &[u8]) -> ! {
    puts(b"[daraja-mac] ");
    puts(msg);
    sys::putc(b'\n');
    let _ = sys::fproc_kill(127);
    sys::exit(1);
}

// ---------------------------------------------------------------------------
// Synthetic libSystem.B.dylib stubs mapped PROT_RX at STUB_DYLIB_RANGE.start.
// System V AMD64 ABI: args rdi, rsi, rdx, rcx, r8, r9; return rax.
// Must move rcx -> r10 before `syscall` because x86_64 SYSCALL clobbers rcx.
// ---------------------------------------------------------------------------
global_asm!(
    r#"
.section .rodata.mac_stubs,"a"
.balign 4096
daraja_mac_stubs_start:

// Entry trampoline: rax=entry, rdi=argc, rsi=argv, rdx=envp, rcx=apple.
daraja_mac_stub_entry:
    xor rbp, rbp
    mov rdi, qword ptr [rip + daraja_mac_slot_argc]
    mov rsi, qword ptr [rip + daraja_mac_slot_argv]
    mov rdx, qword ptr [rip + daraja_mac_slot_envp]
    mov rcx, qword ptr [rip + daraja_mac_slot_apple]
    mov rax, qword ptr [rip + daraja_mac_slot_entry]
    and rsp, -16
    call rax
    mov edi, eax
    jmp daraja_mac_stub_exit

daraja_mac_common_syscall:
    mov r10, rcx
    syscall
daraja_mac_common_ret:
    ret

daraja_mac_stub_exit:         mov eax, 0x3001; jmp daraja_mac_common_syscall
daraja_mac_stub_abort:        mov eax, 0x3002; jmp daraja_mac_common_syscall
daraja_mac_stub_open:         mov eax, 0x3003; jmp daraja_mac_common_syscall
daraja_mac_stub_read:         mov eax, 0x3004; jmp daraja_mac_common_syscall
daraja_mac_stub_write:        mov eax, 0x3005; jmp daraja_mac_common_syscall
daraja_mac_stub_lseek:        mov eax, 0x3006; jmp daraja_mac_common_syscall
daraja_mac_stub_close:        mov eax, 0x3007; jmp daraja_mac_common_syscall
daraja_mac_stub_fstat:        mov eax, 0x3008; jmp daraja_mac_common_syscall
daraja_mac_stub_unlink:       mov eax, 0x3009; jmp daraja_mac_common_syscall
daraja_mac_stub_getcwd:       mov eax, 0x300A; jmp daraja_mac_common_syscall
daraja_mac_stub_getenv:       mov eax, 0x300B; jmp daraja_mac_common_syscall
daraja_mac_stub_puts:         mov eax, 0x300C; jmp daraja_mac_common_syscall
daraja_mac_stub_putchar:      mov eax, 0x300D; jmp daraja_mac_common_syscall
daraja_mac_stub_printf:       mov eax, 0x300E; jmp daraja_mac_common_syscall
daraja_mac_stub_fprintf:      mov eax, 0x300F; jmp daraja_mac_common_syscall
daraja_mac_stub_snprintf:     mov eax, 0x3010; jmp daraja_mac_common_syscall
daraja_mac_stub_fopen:        mov eax, 0x3011; jmp daraja_mac_common_syscall
daraja_mac_stub_fclose:       mov eax, 0x3012; jmp daraja_mac_common_syscall
daraja_mac_stub_fread:        mov eax, 0x3013; jmp daraja_mac_common_syscall
daraja_mac_stub_fwrite:       mov eax, 0x3014; jmp daraja_mac_common_syscall
daraja_mac_stub_fseek:        mov eax, 0x3015; jmp daraja_mac_common_syscall
daraja_mac_stub_ftell:        mov eax, 0x3016; jmp daraja_mac_common_syscall
daraja_mac_stub_fflush:       mov eax, 0x3017; jmp daraja_mac_common_syscall
daraja_mac_stub_malloc:       mov eax, 0x3018; jmp daraja_mac_common_syscall
daraja_mac_stub_calloc:       mov eax, 0x3019; jmp daraja_mac_common_syscall
daraja_mac_stub_realloc:      mov eax, 0x301A; jmp daraja_mac_common_syscall
daraja_mac_stub_free:         mov eax, 0x301B; jmp daraja_mac_common_syscall
daraja_mac_stub_mmap:         mov eax, 0x301C; jmp daraja_mac_common_syscall
daraja_mac_stub_mprotect:     mov eax, 0x301D; jmp daraja_mac_common_syscall
daraja_mac_stub_munmap:       mov eax, 0x301E; jmp daraja_mac_common_syscall
daraja_mac_stub_clock_gettime: mov eax, 0x301F; jmp daraja_mac_common_syscall
daraja_mac_stub_mach_timebase: mov eax, 0x3020; jmp daraja_mac_common_syscall
daraja_mac_stub_mach_abstime: mov eax, 0x3021; jmp daraja_mac_common_syscall
daraja_mac_stub_arc4random:   mov eax, 0x3022; jmp daraja_mac_common_syscall
daraja_mac_stub_remove:       mov eax, 0x3023; jmp daraja_mac_common_syscall

daraja_mac_stub_error:
    movabs rax, {errno_va}
    ret

daraja_mac_stub_ret_zero:
    xor eax, eax
    ret

daraja_mac_stub_memset:
    mov r9, rdi
    mov eax, esi
    mov rcx, rdx
    rep stosb
    mov rax, r9
    ret

daraja_mac_stub_memcpy:
    mov r9, rdi
    mov rcx, rdx
    rep movsb
    mov rax, r9
    ret

daraja_mac_stub_strlen:
    xor eax, eax
1:
    cmp byte ptr [rdi + rax], 0
    je 2f
    inc rax
    jmp 1b
2:
    ret

daraja_mac_stub_strcmp:
1:
    movzx eax, byte ptr [rdi]
    movzx ecx, byte ptr [rsi]
    cmp al, cl
    jne 2f
    test al, al
    jz 3f
    inc rdi
    inc rsi
    jmp 1b
2:
    sub eax, ecx
    ret
3:
    xor eax, eax
    ret

daraja_mac_stub_strncmp:
    test rdx, rdx
    jz 3f
1:
    movzx eax, byte ptr [rdi]
    movzx ecx, byte ptr [rsi]
    cmp al, cl
    jne 2f
    test al, al
    jz 3f
    inc rdi
    inc rsi
    dec rdx
    jnz 1b
3:
    xor eax, eax
    ret
2:
    sub eax, ecx
    ret

daraja_mac_stubs_code_end:
    .balign 8
daraja_mac_slot_entry:  .quad 0
daraja_mac_slot_argc:   .quad 0
daraja_mac_slot_argv:   .quad 0
daraja_mac_slot_envp:   .quad 0
daraja_mac_slot_apple:  .quad 0
daraja_mac_stubs_end:
"#,
    errno_va = const STUB_DATA_ERRNO,
);

extern "C" {
    static daraja_mac_stubs_start: u8;
    static daraja_mac_stubs_code_end: u8;
    static daraja_mac_stubs_end: u8;
    static daraja_mac_stub_entry: u8;
    static daraja_mac_common_ret: u8;
    static daraja_mac_slot_entry: u8;
    static daraja_mac_slot_argc: u8;
    static daraja_mac_slot_argv: u8;
    static daraja_mac_slot_envp: u8;
    static daraja_mac_slot_apple: u8;

    static daraja_mac_stub_exit: u8;
    static daraja_mac_stub_abort: u8;
    static daraja_mac_stub_open: u8;
    static daraja_mac_stub_read: u8;
    static daraja_mac_stub_write: u8;
    static daraja_mac_stub_lseek: u8;
    static daraja_mac_stub_close: u8;
    static daraja_mac_stub_fstat: u8;
    static daraja_mac_stub_unlink: u8;
    static daraja_mac_stub_getcwd: u8;
    static daraja_mac_stub_getenv: u8;
    static daraja_mac_stub_puts: u8;
    static daraja_mac_stub_putchar: u8;
    static daraja_mac_stub_printf: u8;
    static daraja_mac_stub_fprintf: u8;
    static daraja_mac_stub_snprintf: u8;
    static daraja_mac_stub_fopen: u8;
    static daraja_mac_stub_fclose: u8;
    static daraja_mac_stub_fread: u8;
    static daraja_mac_stub_fwrite: u8;
    static daraja_mac_stub_fseek: u8;
    static daraja_mac_stub_ftell: u8;
    static daraja_mac_stub_fflush: u8;
    static daraja_mac_stub_malloc: u8;
    static daraja_mac_stub_calloc: u8;
    static daraja_mac_stub_realloc: u8;
    static daraja_mac_stub_free: u8;
    static daraja_mac_stub_mmap: u8;
    static daraja_mac_stub_mprotect: u8;
    static daraja_mac_stub_munmap: u8;
    static daraja_mac_stub_clock_gettime: u8;
    static daraja_mac_stub_mach_timebase: u8;
    static daraja_mac_stub_mach_abstime: u8;
    static daraja_mac_stub_arc4random: u8;
    static daraja_mac_stub_remove: u8;
    static daraja_mac_stub_error: u8;
    static daraja_mac_stub_ret_zero: u8;
    static daraja_mac_stub_memset: u8;
    static daraja_mac_stub_memcpy: u8;
    static daraja_mac_stub_strlen: u8;
    static daraja_mac_stub_strcmp: u8;
    static daraja_mac_stub_strncmp: u8;
}

fn stub_off(sym: &u8) -> u64 {
    let base = unsafe { &daraja_mac_stubs_start as *const u8 as usize };
    (sym as *const u8 as usize - base) as u64
}

fn stub_va(sym: &u8) -> u64 {
    STUB_DYLIB_RANGE.start + stub_off(sym)
}

struct Kernel;

impl calls::Host for Kernel {
    fn read_mem(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), ()> {
        if buf.is_empty() { return Ok(()); }
        sys::fproc_read(addr, buf).map(|_| ()).map_err(|_| ())
    }
    fn write_mem(&mut self, addr: u64, buf: &[u8]) -> Result<(), ()> {
        if buf.is_empty() { return Ok(()); }
        sys::fproc_write(addr, buf).map(|_| ()).map_err(|_| ())
    }
    fn out(&mut self, fd: u8, bytes: &[u8]) {
        puts(if fd == 1 { b"[daraja] out1 " } else { b"[daraja] out2 " });
        for &b in bytes {
            let d = |x: u8| if x < 10 { b'0' + x } else { b'a' + x - 10 };
            sys::putc(d(b >> 4));
            sys::putc(d(b & 0xF));
        }
        sys::putc(b'\n');
    }
    fn map_mem(&mut self, addr: u64, len: u64, prot: u64) -> Result<(), i64> {
        sys::fproc_map(addr, len, prot).map(|_| ()).map_err(|e| e.0)
    }
    fn unmap_mem(&mut self, addr: u64, len: u64) -> Result<(), i64> {
        sys::fproc_unmap(addr, len).map(|_| ()).map_err(|e| e.0)
    }
    fn protect_mem(&mut self, addr: u64, len: u64, prot: u64) -> Result<(), i64> {
        sys::fproc_protect(addr, len, prot).map(|_| ()).map_err(|e| e.0)
    }
    fn clock_ns(&mut self) -> u64 { sys::clock_monotonic() }
    fn utc_now(&mut self) -> Result<(u64, u32, u32), ()> { sys::time_now().map_err(|_| ()) }
    fn fill_random(&mut self, buf: &mut [u8]) -> bool {
        if buf.is_empty() { return true; }
        sys::random_fill(buf).is_ok()
    }
}

struct VmoArena(Option<&'static mut [u8]>);
impl fs::Arena for VmoArena {
    fn get(&mut self) -> Option<&mut [u8]> { self.0.as_deref_mut() }
    fn ensure(&mut self, min_bytes: usize) -> Option<&mut [u8]> {
        if self.0.is_none() {
            let page = PAGE as usize;
            let sz = ((min_bytes + page - 1) & !(page - 1)) as u64;
            let h = sys::vmo_create(sz).ok()?;
            let at = sys::vmo_map(h, sz).ok()?;
            self.0 = Some(unsafe { core::slice::from_raw_parts_mut(at as *mut u8, sz as usize) });
        }
        self.0.as_deref_mut()
    }
}

fn the_bundle() -> &'static [u8] {
    let mut h = [0u8; bundle::HEADER];
    unsafe { core::ptr::copy_nonoverlapping(BUNDLE_AT as *const u8, h.as_mut_ptr(), bundle::HEADER) };
    let hdr = match bundle::check(&h) {
        Ok(hdr) => hdr,
        Err(_) => fail(b"bundle refused"),
    };
    let ar = unsafe { core::slice::from_raw_parts((BUNDLE_AT + bundle::HEADER as u64) as *const u8, hdr.archive_len) };
    if cpio::check(ar).is_err() {
        fail(b"damaged cpio bundle");
    }
    ar
}

fn resolve_libsystem(sym: &[u8]) -> Option<u64> {
    let sym = sym.strip_prefix(b"_").unwrap_or(sym);
    unsafe {
        match sym {
            b"exit" | b"_exit" => Some(stub_va(&daraja_mac_stub_exit)),
            b"abort" | b"__stack_chk_fail" => Some(stub_va(&daraja_mac_stub_abort)),
            b"__stack_chk_guard" => Some(STUB_DATA_GUARD),
            b"__stdinp" => Some(STUB_DATA_STDINP),
            b"__stdoutp" => Some(STUB_DATA_STDOUTP),
            b"__stderrp" => Some(STUB_DATA_STDERRP),
            b"__error" => Some(stub_va(&daraja_mac_stub_error)),
            b"open" | b"open$NOCANCEL" => Some(stub_va(&daraja_mac_stub_open)),
            b"read" | b"read$NOCANCEL" => Some(stub_va(&daraja_mac_stub_read)),
            b"write" | b"write$NOCANCEL" => Some(stub_va(&daraja_mac_stub_write)),
            b"lseek" => Some(stub_va(&daraja_mac_stub_lseek)),
            b"close" | b"close$NOCANCEL" => Some(stub_va(&daraja_mac_stub_close)),
            b"fstat" | b"fstat$INODE64" | b"fstat64" => Some(stub_va(&daraja_mac_stub_fstat)),
            b"unlink" => Some(stub_va(&daraja_mac_stub_unlink)),
            b"remove" => Some(stub_va(&daraja_mac_stub_remove)),
            b"getcwd" => Some(stub_va(&daraja_mac_stub_getcwd)),
            b"getenv" => Some(stub_va(&daraja_mac_stub_getenv)),
            b"puts" => Some(stub_va(&daraja_mac_stub_puts)),
            b"putchar" => Some(stub_va(&daraja_mac_stub_putchar)),
            b"printf" => Some(stub_va(&daraja_mac_stub_printf)),
            b"fprintf" => Some(stub_va(&daraja_mac_stub_fprintf)),
            b"snprintf" | b"__snprintf_chk" => Some(stub_va(&daraja_mac_stub_snprintf)),
            b"fopen" => Some(stub_va(&daraja_mac_stub_fopen)),
            b"fclose" => Some(stub_va(&daraja_mac_stub_fclose)),
            b"fread" => Some(stub_va(&daraja_mac_stub_fread)),
            b"fwrite" => Some(stub_va(&daraja_mac_stub_fwrite)),
            b"fseek" => Some(stub_va(&daraja_mac_stub_fseek)),
            b"ftell" => Some(stub_va(&daraja_mac_stub_ftell)),
            b"fflush" => Some(stub_va(&daraja_mac_stub_fflush)),
            b"malloc" => Some(stub_va(&daraja_mac_stub_malloc)),
            b"calloc" => Some(stub_va(&daraja_mac_stub_calloc)),
            b"realloc" => Some(stub_va(&daraja_mac_stub_realloc)),
            b"free" => Some(stub_va(&daraja_mac_stub_free)),
            b"mmap" => Some(stub_va(&daraja_mac_stub_mmap)),
            b"mprotect" => Some(stub_va(&daraja_mac_stub_mprotect)),
            b"munmap" => Some(stub_va(&daraja_mac_stub_munmap)),
            b"clock_gettime" => Some(stub_va(&daraja_mac_stub_clock_gettime)),
            b"mach_timebase_info" => Some(stub_va(&daraja_mac_stub_mach_timebase)),
            b"mach_absolute_time" => Some(stub_va(&daraja_mac_stub_mach_abstime)),
            b"arc4random_buf" => Some(stub_va(&daraja_mac_stub_arc4random)),
            b"memset" => Some(stub_va(&daraja_mac_stub_memset)),
            b"memcpy" => Some(stub_va(&daraja_mac_stub_memcpy)),
            b"strlen" => Some(stub_va(&daraja_mac_stub_strlen)),
            b"strcmp" => Some(stub_va(&daraja_mac_stub_strcmp)),
            b"strncmp" => Some(stub_va(&daraja_mac_stub_strncmp)),
            b"cxa_atexit" | b"__cxa_atexit" | b"atexit" | b"dyld_stub_binder" => {
                Some(stub_va(&daraja_mac_stub_ret_zero))
            }
            _ => None,
        }
    }
}

#[inline(never)]
fn load_macho(file: &[u8]) -> u64 {
    let mut img = afri_macho::MachOImage::empty();
    match afri_macho::parse_into(file, MACHO_AREA, &mut img) {
        Ok(()) => {}
        Err(afri_macho::Error::WriteAndExecute) => fail(b"Mach-O segment violates W^X"),
        Err(_) => fail(b"Mach-O executable refused by afri-macho"),
    }
    let slice = &file[img.slice_off..img.slice_off + img.slice_len];

    // Map all validated segments RW initially.
    for s in &img.segments[..img.n_segments] {
        let len = s.map_end - s.map_va;
        if sys::fproc_map(s.map_va, len, sys::PROT_RW).is_err() {
            fail(b"fproc_map refused Mach-O segment");
        }
        if s.filesize > 0 {
            let src = &slice[s.fileoff as usize..(s.fileoff + s.filesize) as usize];
            let mut done = 0usize;
            while done < src.len() {
                let k = (src.len() - done).min(64 * 1024);
                if sys::fproc_write(s.vmaddr + done as u64, &src[done..done + k]).is_err() {
                    fail(b"fproc_write refused Mach-O segment");
                }
                done += k;
            }
        }
    }

    // Apply internal rebases.
    let orig_text = (img.text_vmaddr as i128 - img.slide as i128) as u64;
    for &va in &img.rebase_vas[..img.n_rebases] {
        let mut raw_b = [0u8; 8];
        if sys::fproc_read(va, &mut raw_b).is_err() {
            fail(b"fproc_read failed during Mach-O rebase");
        }
        let raw = u64::from_le_bytes(raw_b);
        let low36 = raw & 0x000F_FFFF_FFFF;
        let unslid = if ((raw >> 51) & 0xFFF != 0) || (raw < orig_text && img.is_pie) {
            if low36 < orig_text { orig_text.wrapping_add(low36) } else { low36 }
        } else {
            raw
        };
        let patched = unslid.wrapping_add(img.slide as u64);
        if sys::fproc_write(va, &patched.to_le_bytes()).is_err() {
            fail(b"fproc_write failed during Mach-O rebase");
        }
    }

    // Bind external libSystem imports cleanly.
    for imp in &img.imports[..img.n_imports] {
        let sym = imp.symbol_name();
        let Some(target) = resolve_libsystem(sym) else {
            puts(b"[daraja-mac] unsupported symbol: ");
            puts(sym);
            sys::putc(b'\n');
            fail(b"unsupported Mach-O symbol");
        };
        let val = (target as i128 + imp.addend as i128) as u64;
        if sys::fproc_write(imp.target_va, &val.to_le_bytes()).is_err() {
            fail(b"fproc_write failed patching GOT/bind slot");
        }
    }

    // Enforce W^X per segment protection and seal relro __DATA_CONST / SG_READ_ONLY GOTs.
    for s in &img.segments[..img.n_segments] {
        let len = s.map_end - s.map_va;
        let relro = (s.flags & afri_macho::SG_READ_ONLY) != 0 || s.name.starts_with(b"__DATA_CONST");
        let prot = if (s.prot & afri_macho::VM_PROT_EXECUTE) != 0 {
            Some(sys::PROT_RX)
        } else if (s.prot & afri_macho::VM_PROT_WRITE) == 0 || relro {
            Some(sys::PROT_R)
        } else {
            None
        };
        if let Some(p) = prot {
            if sys::fproc_protect(s.map_va, len, p).is_err() {
                fail(b"fproc_protect refused sealing Mach-O segment");
            }
        }
    }
    img.entry_va
}

#[inline(never)]
fn setup_env_and_stubs(entry_va: u64, argv_raw: &[u8], env_raw: Option<&[u8]>, ar: &[u8]) -> ! {
    let mut env_p0 = [0u8; 4096];
    let mut env_p1 = [0u8; 4096];
    let el = env::build(env_raw, argv_raw, &mut env_p0, &mut env_p1);
    let (stub_end, common_ret_va) = map_and_patch_stubs(entry_va, &env_p0, &env_p1, &el);

    if sys::fproc_map(STACK_TOP - STACK_LEN, STACK_LEN, sys::PROT_RW).is_err() {
        fail(b"fproc_map refused guest stack");
    }
    let stub_entry = unsafe { stub_va(&daraja_mac_stub_entry) };
    if sys::fproc_start(stub_entry, STACK_TOP).is_err() {
        fail(b"fproc_start refused guest");
    }
    serve_loop(ar, &env_p0, &env_p1, stub_end, common_ret_va);
}

#[inline(never)]
fn map_and_patch_stubs(img_entry_va: u64, env_p0: &[u8; 4096], env_p1: &[u8; 4096], el: &env::EnvLayout) -> (u64, u64) {
    let stubs_len = unsafe {
        (&daraja_mac_stubs_end as *const u8 as usize) - (&daraja_mac_stubs_start as *const u8 as usize)
    };
    if stubs_len > STUB_CODE_MAX {
        fail(b"stub code too large");
    }
    let stub_map_len = ((stubs_len as u64) + PAGE - 1) & !(PAGE - 1);
    let mut sbuf = [0xCCu8; 4096];
    if stub_map_len as usize > sbuf.len() {
        fail(b"stub buffer too small");
    }
    unsafe {
        core::ptr::copy_nonoverlapping(&daraja_mac_stubs_start as *const u8, sbuf.as_mut_ptr(), stubs_len);
        let patch = |buf: &mut [u8], sym: &u8, val: u64| {
            let off = stub_off(sym) as usize;
            buf[off..off + 8].copy_from_slice(&val.to_le_bytes());
        };
        patch(&mut sbuf, &daraja_mac_slot_entry, img_entry_va);
        patch(&mut sbuf, &daraja_mac_slot_argc, el.argc);
        patch(&mut sbuf, &daraja_mac_slot_argv, el.argv_va);
        patch(&mut sbuf, &daraja_mac_slot_envp, el.envp_va);
        patch(&mut sbuf, &daraja_mac_slot_apple, el.apple_va);
    }
    if sys::fproc_map(STUB_DYLIB_RANGE.start, stub_map_len, sys::PROT_RW).is_err()
        || sys::fproc_write(STUB_DYLIB_RANGE.start, &sbuf[..stub_map_len as usize]).is_err()
        || sys::fproc_protect(STUB_DYLIB_RANGE.start, stub_map_len, sys::PROT_RX).is_err()
    {
        fail(b"failed mapping/sealing stub dylib");
    }

    // Synthetic libSystem data page (PROT_RW).
    let mut sdata = [0u8; PAGE as usize];
    let mut guard = [0u8; 8];
    let _ = sys::random_fill(&mut guard);
    guard[0] = 0; // C-string NUL guard byte
    sdata[0x000..0x008].copy_from_slice(&guard);
    sdata[0x008..0x010].copy_from_slice(&crt::file_ptr_for_slot(0).to_le_bytes());
    sdata[0x010..0x018].copy_from_slice(&crt::file_ptr_for_slot(1).to_le_bytes());
    sdata[0x018..0x020].copy_from_slice(&crt::file_ptr_for_slot(2).to_le_bytes());
    if sys::fproc_map(STUB_DATA_VA, PAGE, sys::PROT_RW).is_err() || sys::fproc_write(STUB_DATA_VA, &sdata).is_err() {
        fail(b"failed mapping stub data page");
    }

    // Read-only env / argv / apple page pair (PROT_R).
    if sys::fproc_map(ENV_VA, ENV_LEN, sys::PROT_RW).is_err()
        || sys::fproc_write(ENV_VA, env_p0).is_err()
        || sys::fproc_write(ENV_VA + 4096, env_p1).is_err()
        || sys::fproc_protect(ENV_VA, ENV_LEN, sys::PROT_R).is_err()
    {
        fail(b"failed mapping env/argv block");
    }

    let end = unsafe { STUB_DYLIB_RANGE.start + stub_off(&daraja_mac_stubs_code_end) };
    let ret_va = unsafe { stub_va(&daraja_mac_common_ret) };
    (end, ret_va)
}

#[inline(never)]
fn serve_loop(ar: &[u8], env_p0: &[u8; 4096], env_p1: &[u8; 4096], stub_end: u64, common_ret_va: u64) -> ! {
    let mut arena = VmoArena(None);
    let mut st = calls::State::new_with_env(ar, &mut arena, env_p0, env_p1);
    let mut host = Kernel;
    let mut msg = [0u8; 96];

    loop {
        match sys::wait_one() {
            Ok(s) if s & sys::SIG_READABLE != 0 => {}
            _ => sys::exit(0),
        }
        if sys::channel_read(&mut msg).is_err() {
            continue;
        }
        let kind = u16::from_le_bytes([msg[2], msg[3]]);
        let word = |at: usize| u64::from_le_bytes(msg[at..at + 8].try_into().unwrap_or([0; 8]));
        let (seq, nr, rip, rsp) = (word(8), word(16), word(72), word(80));
        match kind {
            1 => {
                if !calls::stub_rip_ok(rip, stub_end) || rip != common_ret_va {
                    puts(b"[daraja-mac] raw syscall refused outside libSystem stubs\n");
                    puts(b"[daraja] exit 127\n");
                    let _ = sys::fproc_kill(127);
                    continue;
                }
                let a = [word(24), word(32), word(40), word(48), word(56), word(64)];
                let (rk, val) = match calls::handle(&mut host, &mut st, nr, a, rsp) {
                    calls::Action::Ret(v) => (1u16, v),
                    calls::Action::Exit(c) => {
                        puts(b"[daraja] exit ");
                        dec(c);
                        sys::putc(b'\n');
                        (2u16, c)
                    }
                };
                let mut r = [0u8; 24];
                r[0..2].copy_from_slice(&1u16.to_le_bytes());
                r[2..4].copy_from_slice(&rk.to_le_bytes());
                r[8..16].copy_from_slice(&seq.to_le_bytes());
                r[16..24].copy_from_slice(&val.to_le_bytes());
                let _ = sys::channel_write(&r);
            }
            2 => {
                puts(b"[daraja] exit 139 (fault, vector ");
                dec(nr);
                puts(b")\n");
            }
            _ => {}
        }
    }
}

#[no_mangle]
pub extern "C" fn rust_main() -> ! {
    let ar = the_bundle();
    let cpio::Entry::File(file) = cpio::find(ar, b"bin/app").unwrap_or(cpio::Entry::Dir) else {
        fail(b"missing bin/app Mach-O in bundle");
    };
    let argv_raw = match cpio::find(ar, b"daraja/argv") {
        Some(cpio::Entry::File(d)) => d,
        _ => b"bin/app\0",
    };
    let env_raw = match cpio::find(ar, b"daraja/env") {
        Some(cpio::Entry::File(d)) => Some(d),
        _ => None,
    };

    let entry_va = load_macho(file);
    setup_env_and_stubs(entry_va, argv_raw, env_raw, ar);
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    fail(b"panic")
}
