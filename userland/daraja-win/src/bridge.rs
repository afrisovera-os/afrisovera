//! Bare-metal Windows bridge (`daraja-win`, stages W0 and W1a, AFR-0001 7.8):
//! validates DARAJA02 bundle, parses relocatable PE32+ via `afri-pe`, applies DIR64 relocations, builds sealed
//! `STUB_DLL_RANGE` (`PROT_RX` code + `STUB_DLL_DATA_VA` `PROT_RW` data), patches IATs for `kernel32.dll`,
//! `ntdll.dll`, and `msvcrt.dll`, seals PE sections (`PROT_RX` / `PROT_R`), initializes split writable `TEB` (`GS`),
//! read-only `PEB` (`PROT_R`), and read-only `ENV_VA` (`PROT_R`), enforces the `STUB_DLL_RANGE` `common_ret_va` RIP
//! guard on every `KIND_CALL`, and serves `W0` + `W1a` + CRT calls.
//!
//! Written from Microsoft Learn PE/COFF format, Microsoft x64 ABI calling convention, and Win32 / CRT API docs.
//! No Wine, ReactOS, Darling, or Windows SDK source or binary disassembly was read (the clean-room rule).

use crate::sys;
use core::arch::global_asm;
use daraja_win::{
    afri_pe, bundle, calls, cpio, env, fs, mem, CMDLINE_A_VA, CMDLINE_VA, ENV_A_VA, ENV_LEN, ENV_VA,
    PEB_VA, PE_AREA, PROCESS_HEAP_HANDLE, STACK_LEN, STACK_TOP, STUB_CODE_MAX, STUB_DATA_ARGC,
    STUB_DATA_ARGV, STUB_DATA_COMMODE, STUB_DATA_ENVIRON, STUB_DATA_ERRNO, STUB_DATA_FMODE,
    STUB_DATA_INITENV, STUB_DATA_LCONV, STUB_DATA_TLS_BLK, STUB_DATA_TLS_PTR,
    STUB_DLL_DATA_VA, STUB_DLL_RANGE, TEB_VA,
};

const USER_BASE: u64 = 0x0000_0100_0000_0000;
const BUNDLE_AT: u64 = USER_BASE + 0x4000_0000;
const PAGE: u64 = 4096;

fn puts(s: &[u8]) {
    for &c in s {
        sys::putc(c);
    }
}

fn dec(v: u64) {
    let mut b = [0u8; 20];
    let mut n = 0usize;
    let mut x = v;
    loop {
        b[n] = b'0' + (x % 10) as u8;
        n += 1;
        x /= 10;
        if x == 0 {
            break;
        }
    }
    for i in (0..n).rev() {
        sys::putc(b[i]);
    }
}

fn fail(why: &[u8]) -> ! {
    puts(b"[daraja-win] bridge stopped: ");
    puts(why);
    sys::putc(b'\n');
    let _ = sys::fproc_kill(127);
    sys::exit(1)
}

// ------------------------------------------------------------------------------- Microsoft x64 ABI stub DLLs --
// Hypercall stubs preserve nonvolatile `rdi` and `rsi` in [rsp+0x08]/[rsp+0x10] without shifting `rsp`,
// keeping stack args [rsp+0x28], [rsp+0x30], [rsp+0x38] at exact offsets.
global_asm!(
    r#"
.section .rodata.stubs,"a"
.global daraja_win_stubs_start; .hidden daraja_win_stubs_start
.global daraja_win_stubs_code_end; .hidden daraja_win_stubs_code_end
.global daraja_win_stubs_end; .hidden daraja_win_stubs_end
.global daraja_win_stub_entry; .hidden daraja_win_stub_entry
.global daraja_win_common_ret; .hidden daraja_win_common_ret
.global daraja_win_slot_entry; .hidden daraja_win_slot_entry
.global daraja_win_slot_cmdline; .hidden daraja_win_slot_cmdline
.global daraja_win_slot_cmdline_a; .hidden daraja_win_slot_cmdline_a
.global daraja_win_stub_table; .hidden daraja_win_stub_table

daraja_win_stubs_start:
daraja_win_stub_entry:
    sub rsp, 0x30
    mov rax, qword ptr [rip + daraja_win_slot_entry]
    call rax
    mov ecx, eax
    call daraja_win_stub_exit_process

daraja_win_common_syscall:
    mov qword ptr [rsp + 0x08], rdi
    mov qword ptr [rsp + 0x10], rsi
    mov rdi, rcx
    mov rsi, rdx
    mov rdx, r8
    mov r10, r9
    mov r8, qword ptr [rsp + 0x28]
    mov r9, qword ptr [rsp + 0x30]
    syscall
daraja_win_common_ret:
    mov rdi, qword ptr [rsp + 0x08]
    mov rsi, qword ptr [rsp + 0x10]
    ret

// Macro-like table of tiny 7-byte hypercall jumps
daraja_win_stub_get_std_handle:         mov eax, 0x2001; jmp daraja_win_common_syscall
daraja_win_stub_write_file:             mov eax, 0x2002; jmp daraja_win_common_syscall
daraja_win_stub_create_file_w:          mov eax, 0x2003; jmp daraja_win_common_syscall
daraja_win_stub_read_file:              mov eax, 0x2004; jmp daraja_win_common_syscall
daraja_win_stub_close_handle:           mov eax, 0x2005; jmp daraja_win_common_syscall
daraja_win_stub_exit_process:           mov eax, 0x2007; jmp daraja_win_common_syscall
daraja_win_stub_get_process_heap:       mov eax, 0x2008; jmp daraja_win_common_syscall
daraja_win_stub_heap_alloc:             mov eax, 0x2009; jmp daraja_win_common_syscall
daraja_win_stub_heap_realloc:           mov eax, 0x200A; jmp daraja_win_common_syscall
daraja_win_stub_heap_free:              mov eax, 0x200B; jmp daraja_win_common_syscall
daraja_win_stub_heap_size:              mov eax, 0x200C; jmp daraja_win_common_syscall
daraja_win_stub_virtual_alloc:          mov eax, 0x200D; jmp daraja_win_common_syscall
daraja_win_stub_virtual_protect:        mov eax, 0x200E; jmp daraja_win_common_syscall
daraja_win_stub_virtual_free:           mov eax, 0x200F; jmp daraja_win_common_syscall
daraja_win_stub_get_env_strings_w:      mov eax, 0x2010; jmp daraja_win_common_syscall
daraja_win_stub_free_env_strings_w:     mov eax, 0x2011; jmp daraja_win_common_syscall
daraja_win_stub_get_env_var_w:          mov eax, 0x2012; jmp daraja_win_common_syscall
daraja_win_stub_set_file_pointer_ex:    mov eax, 0x2013; jmp daraja_win_common_syscall
daraja_win_stub_delete_file_w:          mov eax, 0x2014; jmp daraja_win_common_syscall
daraja_win_stub_get_file_attrs_w:       mov eax, 0x2015; jmp daraja_win_common_syscall
daraja_win_stub_virtual_query:          mov eax, 0x2016; jmp daraja_win_common_syscall
daraja_win_stub_get_env_var_a:          mov eax, 0x2017; jmp daraja_win_common_syscall
daraja_win_stub_tls_alloc:              mov eax, 0x2018; jmp daraja_win_common_syscall
daraja_win_stub_tls_get_value:          mov eax, 0x2019; jmp daraja_win_common_syscall
daraja_win_stub_tls_set_value:          mov eax, 0x201A; jmp daraja_win_common_syscall
daraja_win_stub_tls_free:               mov eax, 0x201B; jmp daraja_win_common_syscall
daraja_win_stub_get_module_handle_w:    mov eax, 0x201C; jmp daraja_win_common_syscall
daraja_win_stub_get_module_handle_a:    mov eax, 0x201D; jmp daraja_win_common_syscall
daraja_win_stub_get_module_filename_w:  mov eax, 0x201E; jmp daraja_win_common_syscall
daraja_win_stub_get_module_filename_a:  mov eax, 0x201F; jmp daraja_win_common_syscall
daraja_win_stub_qpc:                    mov eax, 0x2020; jmp daraja_win_common_syscall
daraja_win_stub_qpf:                    mov eax, 0x2021; jmp daraja_win_common_syscall
daraja_win_stub_get_sys_time_ft:        mov eax, 0x2022; jmp daraja_win_common_syscall
daraja_win_stub_get_tick_count64:       mov eax, 0x2023; jmp daraja_win_common_syscall
daraja_win_stub_sleep:                  mov eax, 0x2024; jmp daraja_win_common_syscall
daraja_win_stub_mb_to_wc:               mov eax, 0x2025; jmp daraja_win_common_syscall
daraja_win_stub_wc_to_mb:               mov eax, 0x2026; jmp daraja_win_common_syscall
daraja_win_stub_get_file_type:          mov eax, 0x2027; jmp daraja_win_common_syscall
daraja_win_stub_create_file_a:          mov eax, 0x2028; jmp daraja_win_common_syscall
daraja_win_stub_delete_file_a:          mov eax, 0x2029; jmp daraja_win_common_syscall
daraja_win_stub_get_file_attrs_a:       mov eax, 0x202A; jmp daraja_win_common_syscall
daraja_win_stub_get_file_size_ex:       mov eax, 0x202B; jmp daraja_win_common_syscall

daraja_win_stub_getmainargs:            mov eax, 0x2030; jmp daraja_win_common_syscall
daraja_win_stub_iob_func:               mov eax, 0x2031; jmp daraja_win_common_syscall
daraja_win_stub_malloc:                 mov eax, 0x2032; jmp daraja_win_common_syscall
daraja_win_stub_calloc:                 mov eax, 0x2033; jmp daraja_win_common_syscall
daraja_win_stub_realloc:                mov eax, 0x2034; jmp daraja_win_common_syscall
daraja_win_stub_free:                   mov eax, 0x2035; jmp daraja_win_common_syscall
daraja_win_stub_crt_exit:               mov eax, 0x2036; jmp daraja_win_common_syscall
daraja_win_stub_crt_abort:              mov eax, 0x2037; jmp daraja_win_common_syscall
daraja_win_stub_getenv:                 mov eax, 0x2038; jmp daraja_win_common_syscall
daraja_win_stub_fopen:                  mov eax, 0x2039; jmp daraja_win_common_syscall
daraja_win_stub_fclose:                 mov eax, 0x203A; jmp daraja_win_common_syscall
daraja_win_stub_fread:                  mov eax, 0x203B; jmp daraja_win_common_syscall
daraja_win_stub_fwrite:                 mov eax, 0x203C; jmp daraja_win_common_syscall
daraja_win_stub_fseek:                  mov eax, 0x203D; jmp daraja_win_common_syscall
daraja_win_stub_ftell:                  mov eax, 0x203E; jmp daraja_win_common_syscall
daraja_win_stub_fflush:                 mov eax, 0x203F; jmp daraja_win_common_syscall
daraja_win_stub_fputc:                  mov eax, 0x2040; jmp daraja_win_common_syscall
daraja_win_stub_fputs:                  mov eax, 0x2041; jmp daraja_win_common_syscall
daraja_win_stub_puts:                   mov eax, 0x2042; jmp daraja_win_common_syscall
daraja_win_stub_vfprintf:               mov eax, 0x2044; jmp daraja_win_common_syscall
daraja_win_stub_printf:                 mov eax, 0x2045; jmp daraja_win_common_syscall
daraja_win_stub_vprintf:                mov eax, 0x2046; jmp daraja_win_common_syscall
daraja_win_stub_vsnprintf:              mov eax, 0x2048; jmp daraja_win_common_syscall
daraja_win_stub_remove:                 mov eax, 0x204A; jmp daraja_win_common_syscall
daraja_win_stub_strerror:               mov eax, 0x204B; jmp daraja_win_common_syscall
daraja_win_stub_feof:                   mov eax, 0x204C; jmp daraja_win_common_syscall
daraja_win_stub_ferror:                 mov eax, 0x204D; jmp daraja_win_common_syscall
daraja_win_stub_fgets:                  mov eax, 0x204E; jmp daraja_win_common_syscall

// Varargs stubs spill register args into caller's [rsp+0x18]/[rsp+0x20] (free of common_syscall's [0x08/0x10])
daraja_win_stub_fprintf:
    mov qword ptr [rsp + 0x18], r8
    mov qword ptr [rsp + 0x20], r9
    lea r8, [rsp + 0x18]
    mov eax, 0x2043
    jmp daraja_win_common_syscall

daraja_win_stub_snprintf:
    mov qword ptr [rsp + 0x20], r9
    lea r9, [rsp + 0x20]
    mov eax, 0x2047
    jmp daraja_win_common_syscall

daraja_win_stub_sprintf:
    mov qword ptr [rsp + 0x18], r8
    mov qword ptr [rsp + 0x20], r9
    lea r8, [rsp + 0x18]
    mov eax, 0x2049
    jmp daraja_win_common_syscall

// Pure-guest stubs inside STUB_DLL_RANGE
daraja_win_stub_get_command_line_w:
    mov rax, qword ptr [rip + daraja_win_slot_cmdline]
    ret

daraja_win_stub_get_command_line_a:
    mov rax, qword ptr [rip + daraja_win_slot_cmdline_a]
    ret

daraja_win_stub_get_last_error:
    mov eax, dword ptr gs:[0x68]
    ret

daraja_win_stub_set_last_error:
    mov dword ptr gs:[0x68], ecx
    ret

daraja_win_stub_ret_zero:
    xor eax, eax
    ret

daraja_win_stub_ret_one:
    mov eax, 1
    ret

daraja_win_stub_ret_neg_one:
    mov rax, -1
    ret

daraja_win_stub_ret_arg0:
    mov rax, rcx
    ret

daraja_win_stub_terminate_process:
    mov ecx, edx
    jmp daraja_win_stub_exit_process

daraja_win_stub_errno:
    movabs rax, {errno_va}
    ret

daraja_win_stub_localeconv:
    movabs rax, {lconv_va}
    ret

daraja_win_stub_initterm:
    push rbx
    push rsi
    sub rsp, 0x28
    mov rbx, rcx
    mov rsi, rdx
1:
    cmp rbx, rsi
    jae 2f
    mov rax, qword ptr [rbx]
    add rbx, 8
    test rax, rax
    jz 1b
    call rax
    jmp 1b
2:
    add rsp, 0x28
    pop rsi
    pop rbx
    ret

daraja_win_stub_initterm_e:
    push rbx
    push rsi
    sub rsp, 0x28
    mov rbx, rcx
    mov rsi, rdx
1:
    cmp rbx, rsi
    jae 3f
    mov rax, qword ptr [rbx]
    add rbx, 8
    test rax, rax
    jz 1b
    call rax
    test eax, eax
    jnz 2f
    jmp 1b
3:
    xor eax, eax
2:
    add rsp, 0x28
    pop rsi
    pop rbx
    ret

daraja_win_stub_memset:
    mov r9, rcx
    mov r10, rdi
    mov rdi, rcx
    mov eax, edx
    mov rcx, r8
    rep stosb
    mov rdi, r10
    mov rax, r9
    ret

daraja_win_stub_memcpy:
    mov r9, rcx
    mov r10, rdi
    mov r11, rsi
    mov rdi, rcx
    mov rsi, rdx
    mov rcx, r8
    rep movsb
    mov rsi, r11
    mov rdi, r10
    mov rax, r9
    ret

daraja_win_stub_memmove:
    mov r9, rcx
    mov r10, rdi
    mov r11, rsi
    cmp rcx, rdx
    jbe 1f
    lea rax, [rdx + r8]
    cmp rcx, rax
    jae 1f
    test r8, r8
    jz 2f
    lea rdi, [rcx + r8 - 1]
    lea rsi, [rdx + r8 - 1]
    mov rcx, r8
    std
    rep movsb
    cld
    jmp 2f
1:
    mov rdi, rcx
    mov rsi, rdx
    mov rcx, r8
    rep movsb
2:
    mov rsi, r11
    mov rdi, r10
    mov rax, r9
    ret

daraja_win_stub_memcmp:
    xor eax, eax
    test r8, r8
    jz 2f
1:
    movzx r9d, byte ptr [rcx]
    movzx r10d, byte ptr [rdx]
    cmp r9d, r10d
    jne 3f
    inc rcx
    inc rdx
    dec r8
    jnz 1b
2:
    ret
3:
    sub r9d, r10d
    mov eax, r9d
    ret

daraja_win_stub_strlen:
    xor eax, eax
1:
    cmp byte ptr [rcx + rax], 0
    je 2f
    inc rax
    jmp 1b
2:
    ret

daraja_win_stub_wcslen:
    xor eax, eax
1:
    cmp word ptr [rcx + rax * 2], 0
    je 2f
    inc rax
    jmp 1b
2:
    ret

daraja_win_stub_strcmp:
1:
    movzx eax, byte ptr [rcx]
    movzx r9d, byte ptr [rdx]
    cmp eax, r9d
    jne 2f
    test eax, eax
    jz 3f
    inc rcx
    inc rdx
    jmp 1b
2:
    sub eax, r9d
3:
    ret

daraja_win_stub_strncmp:
    xor eax, eax
    test r8, r8
    jz 3f
1:
    movzx eax, byte ptr [rcx]
    movzx r9d, byte ptr [rdx]
    cmp eax, r9d
    jne 2f
    test eax, eax
    jz 3f
    inc rcx
    inc rdx
    dec r8
    jnz 1b
    xor eax, eax
    ret
2:
    sub eax, r9d
3:
    ret

daraja_win_stub_strcpy:
    mov rax, rcx
1:
    mov r9b, byte ptr [rdx]
    mov byte ptr [rcx], r9b
    inc rcx
    inc rdx
    test r9b, r9b
    jnz 1b
    ret

daraja_win_stub_strncpy:
    mov rax, rcx
    test r8, r8
    jz 3f
1:
    mov r9b, byte ptr [rdx]
    mov byte ptr [rcx], r9b
    inc rcx
    dec r8
    jz 3f
    inc rdx
    test r9b, r9b
    jnz 1b
2:
    mov byte ptr [rcx], 0
    inc rcx
    dec r8
    jnz 2b
3:
    ret

daraja_win_stubs_code_end:
    .balign 8
daraja_win_slot_entry:
    .quad 0
daraja_win_slot_cmdline:
    .quad 0
daraja_win_slot_cmdline_a:
    .quad 0
daraja_win_stubs_end:
.section .rodata.stub_table,"a"
.balign 2
daraja_win_stub_table:
    .2byte daraja_win_stub_get_std_handle - daraja_win_stubs_start
    .2byte daraja_win_stub_write_file - daraja_win_stubs_start
    .2byte daraja_win_stub_create_file_w - daraja_win_stubs_start
    .2byte daraja_win_stub_create_file_a - daraja_win_stubs_start
    .2byte daraja_win_stub_read_file - daraja_win_stubs_start
    .2byte daraja_win_stub_close_handle - daraja_win_stubs_start
    .2byte daraja_win_stub_exit_process - daraja_win_stubs_start
    .2byte daraja_win_stub_get_command_line_w - daraja_win_stubs_start
    .2byte daraja_win_stub_get_command_line_a - daraja_win_stubs_start
    .2byte daraja_win_stub_get_last_error - daraja_win_stubs_start
    .2byte daraja_win_stub_set_last_error - daraja_win_stubs_start
    .2byte daraja_win_stub_get_process_heap - daraja_win_stubs_start
    .2byte daraja_win_stub_heap_alloc - daraja_win_stubs_start
    .2byte daraja_win_stub_heap_realloc - daraja_win_stubs_start
    .2byte daraja_win_stub_heap_free - daraja_win_stubs_start
    .2byte daraja_win_stub_heap_size - daraja_win_stubs_start
    .2byte daraja_win_stub_virtual_alloc - daraja_win_stubs_start
    .2byte daraja_win_stub_virtual_protect - daraja_win_stubs_start
    .2byte daraja_win_stub_virtual_free - daraja_win_stubs_start
    .2byte daraja_win_stub_virtual_query - daraja_win_stubs_start
    .2byte daraja_win_stub_get_env_strings_w - daraja_win_stubs_start
    .2byte daraja_win_stub_free_env_strings_w - daraja_win_stubs_start
    .2byte daraja_win_stub_get_env_var_w - daraja_win_stubs_start
    .2byte daraja_win_stub_get_env_var_a - daraja_win_stubs_start
    .2byte daraja_win_stub_set_file_pointer_ex - daraja_win_stubs_start
    .2byte daraja_win_stub_delete_file_w - daraja_win_stubs_start
    .2byte daraja_win_stub_delete_file_a - daraja_win_stubs_start
    .2byte daraja_win_stub_get_file_attrs_w - daraja_win_stubs_start
    .2byte daraja_win_stub_get_file_attrs_a - daraja_win_stubs_start
    .2byte daraja_win_stub_get_file_type - daraja_win_stubs_start
    .2byte daraja_win_stub_tls_alloc - daraja_win_stubs_start
    .2byte daraja_win_stub_tls_get_value - daraja_win_stubs_start
    .2byte daraja_win_stub_tls_set_value - daraja_win_stubs_start
    .2byte daraja_win_stub_tls_free - daraja_win_stubs_start
    .2byte daraja_win_stub_get_module_handle_w - daraja_win_stubs_start
    .2byte daraja_win_stub_get_module_handle_a - daraja_win_stubs_start
    .2byte daraja_win_stub_get_module_filename_w - daraja_win_stubs_start
    .2byte daraja_win_stub_get_module_filename_a - daraja_win_stubs_start
    .2byte daraja_win_stub_qpc - daraja_win_stubs_start
    .2byte daraja_win_stub_qpf - daraja_win_stubs_start
    .2byte daraja_win_stub_get_sys_time_ft - daraja_win_stubs_start
    .2byte daraja_win_stub_get_tick_count64 - daraja_win_stubs_start
    .2byte daraja_win_stub_sleep - daraja_win_stubs_start
    .2byte daraja_win_stub_mb_to_wc - daraja_win_stubs_start
    .2byte daraja_win_stub_wc_to_mb - daraja_win_stubs_start
    .2byte daraja_win_stub_ret_zero - daraja_win_stubs_start
    .2byte daraja_win_stub_ret_one - daraja_win_stubs_start
    .2byte daraja_win_stub_ret_neg_one - daraja_win_stubs_start
    .2byte daraja_win_stub_ret_arg0 - daraja_win_stubs_start
    .2byte daraja_win_stub_terminate_process - daraja_win_stubs_start
    .2byte daraja_win_stub_getmainargs - daraja_win_stubs_start
    .2byte daraja_win_stub_iob_func - daraja_win_stubs_start
    .2byte daraja_win_stub_malloc - daraja_win_stubs_start
    .2byte daraja_win_stub_calloc - daraja_win_stubs_start
    .2byte daraja_win_stub_realloc - daraja_win_stubs_start
    .2byte daraja_win_stub_free - daraja_win_stubs_start
    .2byte daraja_win_stub_crt_exit - daraja_win_stubs_start
    .2byte daraja_win_stub_crt_abort - daraja_win_stubs_start
    .2byte daraja_win_stub_getenv - daraja_win_stubs_start
    .2byte daraja_win_stub_fopen - daraja_win_stubs_start
    .2byte daraja_win_stub_fclose - daraja_win_stubs_start
    .2byte daraja_win_stub_fread - daraja_win_stubs_start
    .2byte daraja_win_stub_fwrite - daraja_win_stubs_start
    .2byte daraja_win_stub_fseek - daraja_win_stubs_start
    .2byte daraja_win_stub_ftell - daraja_win_stubs_start
    .2byte daraja_win_stub_fflush - daraja_win_stubs_start
    .2byte daraja_win_stub_fputc - daraja_win_stubs_start
    .2byte daraja_win_stub_fputs - daraja_win_stubs_start
    .2byte daraja_win_stub_puts - daraja_win_stubs_start
    .2byte daraja_win_stub_fprintf - daraja_win_stubs_start
    .2byte daraja_win_stub_vfprintf - daraja_win_stubs_start
    .2byte daraja_win_stub_printf - daraja_win_stubs_start
    .2byte daraja_win_stub_vprintf - daraja_win_stubs_start
    .2byte daraja_win_stub_snprintf - daraja_win_stubs_start
    .2byte daraja_win_stub_vsnprintf - daraja_win_stubs_start
    .2byte daraja_win_stub_sprintf - daraja_win_stubs_start
    .2byte daraja_win_stub_remove - daraja_win_stubs_start
    .2byte daraja_win_stub_strerror - daraja_win_stubs_start
    .2byte daraja_win_stub_feof - daraja_win_stubs_start
    .2byte daraja_win_stub_ferror - daraja_win_stubs_start
    .2byte daraja_win_stub_fgets - daraja_win_stubs_start
    .2byte daraja_win_stub_errno - daraja_win_stubs_start
    .2byte daraja_win_stub_localeconv - daraja_win_stubs_start
    .2byte daraja_win_stub_initterm - daraja_win_stubs_start
    .2byte daraja_win_stub_initterm_e - daraja_win_stubs_start
    .2byte daraja_win_stub_memcpy - daraja_win_stubs_start
    .2byte daraja_win_stub_memmove - daraja_win_stubs_start
    .2byte daraja_win_stub_memset - daraja_win_stubs_start
    .2byte daraja_win_stub_memcmp - daraja_win_stubs_start
    .2byte daraja_win_stub_strlen - daraja_win_stubs_start
    .2byte daraja_win_stub_strcmp - daraja_win_stubs_start
    .2byte daraja_win_stub_strncmp - daraja_win_stubs_start
    .2byte daraja_win_stub_strcpy - daraja_win_stubs_start
    .2byte daraja_win_stub_strncpy - daraja_win_stubs_start
    .2byte daraja_win_stub_wcslen - daraja_win_stubs_start
    .2byte daraja_win_stub_get_file_size_ex - daraja_win_stubs_start
"#,
    errno_va = const STUB_DATA_ERRNO,
    lconv_va = const STUB_DATA_LCONV,
);

const NUM_STUBS: usize = 96;

extern "C" {
    static daraja_win_stubs_start: u8;
    static daraja_win_stubs_code_end: u8;
    static daraja_win_stubs_end: u8;
    static daraja_win_stub_entry: u8;
    static daraja_win_common_ret: u8;
    static daraja_win_slot_entry: u8;
    static daraja_win_slot_cmdline: u8;
    static daraja_win_slot_cmdline_a: u8;
    static daraja_win_stub_table: [u16; NUM_STUBS];
}

fn stub_off(sym: &u8) -> u64 {
    let base = unsafe { &daraja_win_stubs_start as *const u8 as usize };
    (sym as *const u8 as usize - base) as u64
}

fn stub_va(sym: &u8) -> u64 {
    STUB_DLL_RANGE.start + stub_off(sym)
}

// --------------------------------------------------------------------------------------- Host & Arena --
struct Kernel;

impl calls::Host for Kernel {
    fn read_mem(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), ()> {
        if buf.is_empty() {
            return Ok(());
        }
        sys::fproc_read(addr, buf).map(|_| ()).map_err(|_| ())
    }
    fn write_mem(&mut self, addr: u64, buf: &[u8]) -> Result<(), ()> {
        if buf.is_empty() {
            return Ok(());
        }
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
    fn set_last_error(&mut self, err: u32) -> Result<(), ()> {
        sys::fproc_write(TEB_VA + 0x68, &err.to_le_bytes()).map(|_| ()).map_err(|_| ())
    }
    fn note(&mut self, line: &[u8]) {
        puts(line);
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
    fn clock_ns(&mut self) -> u64 {
        sys::clock_monotonic()
    }
    fn utc_now(&mut self) -> Result<(u64, u32, u32), ()> {
        sys::time_now().map_err(|_| ())
    }
    fn sleep_ms(&mut self, ms: u64) {
        sys::sleep_ms(ms);
    }
}

struct VmoArena(Option<&'static mut [u8]>);

impl fs::Arena for VmoArena {
    fn get(&mut self) -> Option<&mut [u8]> {
        self.0.as_deref_mut()
    }
    fn ensure(&mut self, min_bytes: usize) -> Option<&mut [u8]> {
        if self.0.is_none() {
            let page = PAGE as usize;
            let sz = ((min_bytes + page - 1) & !(page - 1)) as u64;
            let h = sys::vmo_create(sz).ok()?;
            let at = sys::vmo_map(h, sz).ok()?;
            // SAFETY: vmo_map(h, sz) mapped `sz` writable zeroed bytes at `at` for this process's lifetime.
            let slice = unsafe { core::slice::from_raw_parts_mut(at as *mut u8, sz as usize) };
            self.0 = Some(slice);
        }
        self.0.as_deref_mut()
    }
}

fn the_bundle() -> &'static [u8] {
    let mut h = [0u8; bundle::HEADER];
    // SAFETY: kernel maps at least 1 page at BUNDLE_AT before bridge start.
    unsafe { core::ptr::copy_nonoverlapping(BUNDLE_AT as *const u8, h.as_mut_ptr(), bundle::HEADER) };
    let hdr = match bundle::check(&h) {
        Ok(hdr) => hdr,
        Err(bundle::Refused::BadMagic) => fail(b"bundle refused: not DARAJA02"),
        Err(bundle::Refused::ReservedNotZero) => fail(b"bundle refused: reserved header bytes not 0"),
        Err(bundle::Refused::LengthPastMapping) => fail(b"bundle refused: length past mapping"),
    };
    // SAFETY: bundle::check verified archive_len fits within mapped pages.
    let ar = unsafe {
        core::slice::from_raw_parts((BUNDLE_AT + bundle::HEADER as u64) as *const u8, hdr.archive_len)
    };
    if cpio::check(ar).is_err() {
        fail(b"bundle refused: damaged cpio archive");
    }
    ar
}

fn eq_ascii_icase(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(&x, &y)| x.to_ascii_lowercase() == y.to_ascii_lowercase())
}

const K32_IMPORTS: &[u8] = b"\x01GetStdHandle\0\x02WriteFile\0\x03CreateFileW\0\x04CreateFileA\0\x05ReadFile\0\x06CloseHandle\0\x07ExitProcess\0\x08GetCommandLineW\0\x09GetCommandLineA\0\x0aGetLastError\0\x0bSetLastError\0\x0cGetProcessHeap\0\x0dHeapAlloc\0\x0eHeapReAlloc\0\x0fHeapFree\0\x10HeapSize\0\x11VirtualAlloc\0\x12VirtualProtect\0\x13VirtualFree\0\x14VirtualQuery\0\x15GetEnvironmentStringsW\0\x16FreeEnvironmentStringsW\0\x17GetEnvironmentVariableW\0\x18GetEnvironmentVariableA\0\x19SetFilePointerEx\0\x1aDeleteFileW\0\x1bDeleteFileA\0\x1cGetFileAttributesW\0\x1dGetFileAttributesA\0\x1eGetFileType\0\x1fTlsAlloc\0\x20TlsGetValue\0\x21TlsSetValue\0\x22TlsFree\0\x23GetModuleHandleW\0\x24GetModuleHandleA\0\x25GetModuleFileNameW\0\x26GetModuleFileNameA\0\x27QueryPerformanceCounter\0\x28QueryPerformanceFrequency\0\x29GetSystemTimeAsFileTime\0\x2aGetTickCount64\0\x2bSleep\0\x2cMultiByteToWideChar\0\x2dWideCharToMultiByte\0\x2eInitializeCriticalSection\0\x2eEnterCriticalSection\0\x2eLeaveCriticalSection\0\x2eDeleteCriticalSection\0\x2eSetUnhandledExceptionFilter\0\x2eUnhandledExceptionFilter\0\x2eIsDebuggerPresent\0\x2eIsDBCSLeadByteEx\0\x2fInitializeCriticalSectionAndSpinCount\0\x2fGetCurrentProcessId\0\x2fGetCurrentThreadId\0\x30GetCurrentProcess\0\x31EncodePointer\0\x31DecodePointer\0\x32TerminateProcess\0\x60GetFileSizeEx\0";

const CRT_IMPORTS: &[u8] = b"\x2e__set_app_type\0\x2e__setusermatherr\0\x2e_lock\0\x2e_unlock\0\x2e_cexit\0\x2esignal\0\x2e___lc_codepage_func\0\x2eatexit\0\x2f__C_specific_handler\0\x2f___mb_cur_max_func\0\x31_onexit\0\x33__getmainargs\0\x34__iob_func\0\x35malloc\0\x36calloc\0\x37realloc\0\x38free\0\x39exit\0\x39_exit\0\x39_amsg_exit\0\x3aabort\0\x3bgetenv\0\x3cfopen\0\x3dfclose\0\x3efread\0\x3ffwrite\0\x40fseek\0\x41ftell\0\x42fflush\0\x43fputc\0\x43putc\0\x44fputs\0\x45puts\0\x46fprintf\0\x47vfprintf\0\x48printf\0\x49vprintf\0\x4asnprintf\0\x4a_snprintf\0\x4bvsnprintf\0\x4b_vsnprintf\0\x4csprintf\0\x4dremove\0\x4estrerror\0\x4ffeof\0\x50ferror\0\x51fgets\0\x52_errno\0\x53localeconv\0\x54_initterm\0\x55_initterm_e\0\x56memcpy\0\x57memmove\0\x58memset\0\x59memcmp\0\x5astrlen\0\x5bstrcmp\0\x5cstrncmp\0\x5dstrcpy\0\x5estrncpy\0\x5fwcslen\0\x80_commode\0\x81_fmode\0\x82__argc\0\x83__argv\0\x84__initenv\0\x85_environ\0";

fn lookup_packed(table: &[u8], func: &[u8]) -> Option<u64> {
    let mut i = 0usize;
    while i < table.len() {
        let tag = table[i];
        i += 1;
        let start = i;
        while i < table.len() && table[i] != 0 {
            i += 1;
        }
        if &table[start..i] == func {
            return match tag {
                0x80 => Some(STUB_DATA_COMMODE),
                0x81 => Some(STUB_DATA_FMODE),
                0x82 => Some(STUB_DATA_ARGC),
                0x83 => Some(STUB_DATA_ARGV),
                0x84 => Some(STUB_DATA_INITENV),
                0x85 => Some(STUB_DATA_ENVIRON),
                id if (id as usize) >= 1 && (id as usize) <= NUM_STUBS => {
                    let off = unsafe { daraja_win_stub_table[id as usize - 1] } as u64;
                    Some(STUB_DLL_RANGE.start + off)
                }
                _ => None,
            };
        }
        i += 1;
    }
    None
}

fn resolve_import(dll: &[u8], func: &[u8]) -> Option<u64> {
    if eq_ascii_icase(dll, b"kernel32.dll") {
        lookup_packed(K32_IMPORTS, func)
    } else if eq_ascii_icase(dll, b"ntdll.dll") && func == b"RtlExitUserProcess" {
        let off = unsafe { daraja_win_stub_table[6] } as u64;
        Some(STUB_DLL_RANGE.start + off)
    } else if eq_ascii_icase(dll, b"msvcrt.dll") {
        lookup_packed(CRT_IMPORTS, func)
    } else {
        None
    }
}

fn load_pe(file: &[u8]) -> afri_pe::PeImage {
    let img = match afri_pe::parse(file, PE_AREA) {
        Ok(img) => img,
        Err(afri_pe::Error::NotRelocatable) => fail(b"non-relocatable PE32+ executable refused (DYNAMIC_BASE required)"),
        Err(afri_pe::Error::WriteAndExecute) => fail(b"PE32+ section violates W^X"),
        Err(afri_pe::Error::GuiNotSupported) => fail(b"GUI PE32+ subsystem not supported"),
        Err(afri_pe::Error::OrdinalImportNotSupported) => fail(b"ordinal import refused"),
        Err(_) => fail(b"PE32+ executable refused by afri-pe"),
    };

    let first_sec_page = img.sections().first().map_or(img.reloc_base + PAGE, |s| s.pages().start);
    if first_sec_page > img.reloc_base {
        let max_hdr = (first_sec_page - img.reloc_base) as usize;
        let hdr_copy = file.len().min(max_hdr).min(0x4000);
        let hdr_pages = ((hdr_copy as u64) + PAGE - 1) & !(PAGE - 1);
        if hdr_pages > 0 {
            if sys::fproc_map(img.reloc_base, hdr_pages, sys::PROT_RW).is_err()
                || sys::fproc_write(img.reloc_base, &file[..hdr_copy]).is_err()
                || sys::fproc_protect(img.reloc_base, hdr_pages, sys::PROT_R).is_err()
            {
                fail(b"fproc_map refused PE headers");
            }
        }
    }

    for s in img.sections() {
        let pages = s.pages();
        let len = pages.end - pages.start;
        if sys::fproc_map(pages.start, len, sys::PROT_RW).is_err() {
            fail(b"fproc_map refused a PE section");
        }
        let bytes = &file[s.offset as usize..(s.offset + s.filesz) as usize];
        let mut done = 0usize;
        while done < bytes.len() {
            let k = (bytes.len() - done).min(64 * 1024);
            if sys::fproc_write(s.vaddr + done as u64, &bytes[done..done + k]).is_err() {
                fail(b"fproc_write refused a PE section");
            }
            done += k;
        }
    }

    if img.delta != 0 {
        img.for_each_reloc(file, |r| {
            let mut raw = [0u8; 8];
            if sys::fproc_read(r.target_vaddr, &mut raw).is_err() {
                fail(b"fproc_read failed during DIR64 relocation");
            }
            let patched = u64::from_le_bytes(raw).wrapping_add(img.delta);
            if sys::fproc_write(r.target_vaddr, &patched.to_le_bytes()).is_err() {
                fail(b"fproc_write failed during DIR64 relocation");
            }
        });
    }

    img.for_each_import(file, |imp| {
        let Some(target) = resolve_import(imp.dll, imp.func) else {
            puts(b"[daraja-win] unsupported import: ");
            puts(imp.dll);
            puts(b"!");
            puts(imp.func);
            sys::putc(b'\n');
            fail(b"unsupported Windows import in W1a");
        };
        if sys::fproc_write(imp.iat_vaddr, &target.to_le_bytes()).is_err() {
            fail(b"fproc_write failed patching IAT");
        }
    });

    for s in img.sections() {
        let pages = s.pages();
        let len = pages.end - pages.start;
        let prot = if s.is_exec() {
            Some(sys::PROT_RX)
        } else if !s.is_write() {
            Some(sys::PROT_R)
        } else {
            None
        };
        if let Some(p) = prot {
            if sys::fproc_protect(pages.start, len, p).is_err() {
                fail(b"fproc_protect refused sealing PE section");
            }
        }
    }

    img
}

fn setup_runtime(
    img: &afri_pe::PeImage,
    argv_raw: &[u8],
    env_p0: &[u8; 4096],
    env_p1: &[u8; 4096],
    env_layout: &env::EnvLayout,
) -> (u64, u64) {
    // 1. Map, populate, and seal STUB_DLL_RANGE code pages (<= 64 KiB, PROT_RX).
    let stubs_len = unsafe {
        (&daraja_win_stubs_end as *const u8 as usize) - (&daraja_win_stubs_start as *const u8 as usize)
    };
    if stubs_len > STUB_CODE_MAX {
        fail(b"stub DLL code exceeds 64 KiB cap");
    }
    let stub_map_len = ((stubs_len as u64) + PAGE - 1) & !(PAGE - 1);
    let mut stub_buf = [0xCCu8; 8192];
    if stub_map_len as usize > stub_buf.len() {
        fail(b"stub DLL buffer too small");
    }
    // SAFETY: copying static stub rodata bytes into local buffer.
    unsafe {
        core::ptr::copy_nonoverlapping(&daraja_win_stubs_start as *const u8, stub_buf.as_mut_ptr(), stubs_len);
    }
    let off_entry = unsafe { stub_off(&daraja_win_slot_entry) as usize };
    let off_cmd = unsafe { stub_off(&daraja_win_slot_cmdline) as usize };
    let off_cmd_a = unsafe { stub_off(&daraja_win_slot_cmdline_a) as usize };
    stub_buf[off_entry..off_entry + 8].copy_from_slice(&img.entry_vaddr.to_le_bytes());
    stub_buf[off_cmd..off_cmd + 8].copy_from_slice(&CMDLINE_VA.to_le_bytes());
    stub_buf[off_cmd_a..off_cmd_a + 8].copy_from_slice(&CMDLINE_A_VA.to_le_bytes());

    if sys::fproc_map(STUB_DLL_RANGE.start, stub_map_len, sys::PROT_RW).is_err()
        || sys::fproc_write(STUB_DLL_RANGE.start, &stub_buf[..stub_map_len as usize]).is_err()
        || sys::fproc_protect(STUB_DLL_RANGE.start, stub_map_len, sys::PROT_RX).is_err()
    {
        fail(b"failed mapping or sealing stub DLL code");
    }

    // 2. Map writable STUB_DLL_DATA_VA (4 KiB, PROT_RW) for msvcrt data exports.
    let mut sdata = [0u8; PAGE as usize];
    let argc_i32 = env_layout.argc as i32;
    sdata[0x010..0x014].copy_from_slice(&argc_i32.to_le_bytes());
    sdata[0x018..0x020].copy_from_slice(&env_layout.argv_va.to_le_bytes());
    sdata[0x020..0x028].copy_from_slice(&env_layout.envp_va.to_le_bytes());
    sdata[0x028..0x030].copy_from_slice(&env_layout.envp_va.to_le_bytes());
    sdata[0x040..0x048].copy_from_slice(&STUB_DATA_TLS_BLK.to_le_bytes());
    // lconv: decimal_point = "." (+0x140), empty = "" (+0x142)
    sdata[0x140..0x143].copy_from_slice(b".\0\0");
    let dot_va = STUB_DATA_LCONV + 0x80;
    let empty_va = STUB_DATA_LCONV + 0x82;
    sdata[0x0C0..0x0C8].copy_from_slice(&dot_va.to_le_bytes());
    for slot in 1..10usize {
        let at = 0x0C0 + slot * 8;
        sdata[at..at + 8].copy_from_slice(&empty_va.to_le_bytes());
    }
    // FILE[0..3] (_iobuf): stdin, stdout, stderr
    for i in 0..3usize {
        let base = 0x200 + i * 48;
        let flag: i32 = if i == 0 { 1 } else { 2 };
        let fd: i32 = i as i32;
        sdata[base + 0x18..base + 0x1C].copy_from_slice(&flag.to_le_bytes());
        sdata[base + 0x1C..base + 0x20].copy_from_slice(&fd.to_le_bytes());
    }
    if sys::fproc_map(STUB_DLL_DATA_VA, PAGE, sys::PROT_RW).is_err()
        || sys::fproc_write(STUB_DLL_DATA_VA, &sdata).is_err()
    {
        fail(b"failed initializing stub DLL data page");
    }

    // 3. Map writable TEB page (0x100_3010_0000, PROT_RW, GS base).
    let mut teb = [0u8; PAGE as usize];
    teb[0x08..0x10].copy_from_slice(&STACK_TOP.to_le_bytes());
    teb[0x10..0x18].copy_from_slice(&(STACK_TOP - STACK_LEN).to_le_bytes());
    teb[0x30..0x38].copy_from_slice(&TEB_VA.to_le_bytes());
    teb[0x58..0x60].copy_from_slice(&STUB_DATA_TLS_PTR.to_le_bytes());
    teb[0x60..0x68].copy_from_slice(&PEB_VA.to_le_bytes());
    if sys::fproc_map(TEB_VA, PAGE, sys::PROT_RW).is_err()
        || sys::fproc_write(TEB_VA, &teb).is_err()
        || sys::fproc_set_tls(1, TEB_VA).is_err()
    {
        fail(b"failed initializing TEB and GS");
    }

    // 4. Map and seal read-only PEB + RTL_USER_PROCESS_PARAMETERS + CommandLineW/A.
    let mut peb = [0u8; PAGE as usize];
    let params_off = 0x100usize;
    let params_va = PEB_VA + params_off as u64;
    peb[0x10..0x18].copy_from_slice(&img.reloc_base.to_le_bytes()); // ImageBaseAddress
    peb[0x20..0x28].copy_from_slice(&params_va.to_le_bytes());
    peb[0x30..0x38].copy_from_slice(&PROCESS_HEAP_HANDLE.to_le_bytes()); // ProcessHeap
    peb[params_off + 0x20..params_off + 0x28].copy_from_slice(&1u64.to_le_bytes());
    peb[params_off + 0x28..params_off + 0x30].copy_from_slice(&2u64.to_le_bytes());
    peb[params_off + 0x30..params_off + 0x38].copy_from_slice(&3u64.to_le_bytes());
    peb[params_off + 0x80..params_off + 0x88].copy_from_slice(&ENV_VA.to_le_bytes()); // Environment

    let cmd_off = 0x200usize;
    let cmd_a_off = 0x800usize;
    let mut wpos = cmd_off;
    let mut apos = cmd_a_off;
    let mut first = true;
    for arg in argv_raw.split(|&b| b == 0).filter(|a| !a.is_empty()) {
        if !first {
            if wpos + 2 < cmd_a_off - 2 {
                peb[wpos..wpos + 2].copy_from_slice(&(b' ' as u16).to_le_bytes());
                wpos += 2;
            }
            if apos + 1 < PAGE as usize - 1 {
                peb[apos] = b' ';
                apos += 1;
            }
        }
        first = false;
        for &b in arg {
            if apos + 1 < PAGE as usize - 1 {
                peb[apos] = b;
                apos += 1;
            }
            if wpos + 2 < cmd_a_off - 2 {
                let u: u16 = if b < 0x80 { b as u16 } else { b'?' as u16 };
                peb[wpos..wpos + 2].copy_from_slice(&u.to_le_bytes());
                wpos += 2;
            }
        }
    }
    let byte_len = (wpos - cmd_off) as u16;
    peb[params_off + 0x70..params_off + 0x72].copy_from_slice(&byte_len.to_le_bytes());
    peb[params_off + 0x72..params_off + 0x74].copy_from_slice(&(byte_len + 2).to_le_bytes());
    peb[params_off + 0x78..params_off + 0x80].copy_from_slice(&CMDLINE_VA.to_le_bytes());

    if sys::fproc_map(PEB_VA, PAGE, sys::PROT_RW).is_err()
        || sys::fproc_write(PEB_VA, &peb).is_err()
        || sys::fproc_protect(PEB_VA, PAGE, sys::PROT_R).is_err()
    {
        fail(b"failed mapping or sealing PEB");
    }

    // 5. Map and seal read-only ENV_VA (8 KiB: page 0 UTF-16LE, page 1 ANSI envp/argv).
    if sys::fproc_map(ENV_VA, ENV_LEN, sys::PROT_RW).is_err()
        || sys::fproc_write(ENV_VA, env_p0).is_err()
        || sys::fproc_write(ENV_A_VA, env_p1).is_err()
        || sys::fproc_protect(ENV_VA, ENV_LEN, sys::PROT_R).is_err()
    {
        fail(b"failed mapping or sealing ENV_VA");
    }

    unsafe {
        (
            stub_va(&daraja_win_stubs_code_end),
            stub_va(&daraja_win_common_ret),
        )
    }
}

global_asm!(
    r#"
.section .text.entry
.global _start
_start:
    and rsp, -16
    call rust_main
    ud2
"#
);

fn find_exe_in_bundle(ar: &[u8]) -> (&[u8], &[u8], [u8; 260], usize) {
    let Some(cpio::Entry::File(argv_raw)) = cpio::find(ar, b"daraja/argv") else {
        fail(b"no daraja/argv in the bundle");
    };
    let mut exe_raw: Option<&[u8]> = None;
    for a in argv_raw.split(|&c| c == 0).filter(|a| !a.is_empty()) {
        exe_raw = Some(a);
        break;
    }
    let Some(exe_name) = exe_raw else {
        fail(b"daraja/argv is empty");
    };
    let mut norm = [0u8; 4096];
    let Some(path) = cpio::normalise(exe_name, &mut norm) else {
        fail(b"argv[0] leaves the bundle");
    };
    let Some(cpio::Entry::File(file)) = cpio::find(ar, path) else {
        fail(b"argv[0] is not a file in the bundle");
    };
    let mut name_copy = [0u8; 260];
    let nlen = path.len().min(name_copy.len());
    name_copy[..nlen].copy_from_slice(&path[..nlen]);
    (argv_raw, file, name_copy, nlen)
}

#[no_mangle]
pub extern "C" fn rust_main() -> ! {
    let ar = the_bundle();
    let (argv_raw, file, exe_name, exe_nlen) = find_exe_in_bundle(ar);
    let env_raw = match cpio::find(ar, b"daraja/env") {
        Some(cpio::Entry::File(d)) => Some(d),
        _ => None,
    };

    let mut env_p0 = [0u8; 4096];
    let mut env_p1 = [0u8; 4096];
    let env_layout = env::build(env_raw, argv_raw, &mut env_p0, &mut env_p1);

    let img = load_pe(file);
    let (stub_code_end, common_ret_va) = setup_runtime(&img, argv_raw, &env_p0, &env_p1, &env_layout);

    if sys::fproc_map(STACK_TOP - STACK_LEN, STACK_LEN, sys::PROT_RW).is_err() {
        fail(b"fproc_map refused Windows stack");
    }
    let entry_va = unsafe { stub_va(&daraja_win_stub_entry) };
    if sys::fproc_start(entry_va, STACK_TOP).is_err() {
        fail(b"fproc_start refused Windows program");
    }

    let mut arena = VmoArena(None);
    let mut files = calls::Files::new_with_env(ar, &mut arena, &env_p0, &env_p1, env_layout);
    let mut secs = [(0u64, 0u64, 0u32); 16];
    let mut sec_n = 0usize;
    for s in img.sections() {
        if sec_n < secs.len() {
            let p = s.pages();
            let prot = if s.is_exec() {
                mem::PAGE_EXECUTE_READ
            } else if s.is_write() {
                mem::PAGE_READWRITE
            } else {
                mem::PAGE_READONLY
            };
            secs[sec_n] = (p.start, p.end, prot);
            sec_n += 1;
        }
    }
    files.set_pe_info(img.reloc_base, &secs[..sec_n], &exe_name[..exe_nlen]);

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
                // Mandatory STUB_DLL_RANGE RIP guard: refuse raw syscall outside sealed common_ret_va.
                if !calls::stub_rip_ok(rip, stub_code_end) || rip != common_ret_va {
                    puts(b"[daraja-win] raw syscall refused outside stub DLLs\n");
                    puts(b"[daraja] exit 127\n");
                    let _ = sys::fproc_kill(127);
                    continue;
                }
                let a = [word(24), word(32), word(40), word(48), word(56), word(64)];
                let (rk, value) = match calls::handle(&mut host, &mut files, nr, a, rsp) {
                    calls::Action::Ret(v) => (1u16, v),
                    calls::Action::Exit(code) => {
                        puts(b"[daraja] exit ");
                        dec(code);
                        sys::putc(b'\n');
                        (2u16, code)
                    }
                };
                let mut r = [0u8; 24];
                r[0..2].copy_from_slice(&1u16.to_le_bytes());
                r[2..4].copy_from_slice(&rk.to_le_bytes());
                r[8..16].copy_from_slice(&seq.to_le_bytes());
                r[16..24].copy_from_slice(&value.to_le_bytes());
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

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    fail(b"panic")
}
