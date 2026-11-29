//! daraja-win: Daraja's clean-room Windows bridge (stages W0 and W1a, AFR-0001 7.8).
//!
//! Written from:
//! - Microsoft Learn PE/COFF format specification;
//! - Microsoft Learn x64 ABI conventions (`rcx, rdx, r8, r9`, 32-byte shadow space, nonvolatile `rdi`/`rsi`);
//! - Microsoft Learn Win32 API and CRT docs (`GetStdHandle`, `WriteFile`, `CreateFileW`, `ReadFile`, `CloseHandle`,
//!   `GetCommandLineW`, `GetLastError`, `ExitProcess`, `GetProcessHeap`, `HeapAlloc`, `HeapReAlloc`, `HeapFree`,
//!   `HeapSize`, `VirtualAlloc`, `VirtualProtect`, `VirtualFree`, `VirtualQuery`, `GetEnvironmentStringsW`,
//!   `FreeEnvironmentStringsW`, `GetEnvironmentVariableW`, `SetFilePointerEx`, `DeleteFileW`, `GetFileAttributesW`,
//!   `TlsAlloc`/`TlsGetValue`/`TlsSetValue`/`TlsFree`, `msvcrt.dll` runtime, and Win32 System Error Codes);
//! - GNU cpio "newc" archive specification for `DARAJA02` bundles.
//!
//! No Wine, ReactOS, Darling, or Windows SDK source or binary disassembly was read (the clean-room rule).

#![no_std]
#![forbid(unsafe_code)]

pub mod bundle;
pub mod calls;
pub mod cpio;
pub mod crt;
pub mod env;
pub mod fs;
pub mod mem;
pub mod winpath;

pub use afri_pe;

/// Rebased PE32+ image area: 0x100_0000_0000..0x100_2FFF_F000 (leaves one unmapped guard page below
/// STUB_DLL_RANGE 0x100_3000_0000..0x100_3010_0000).
pub const PE_AREA: core::ops::Range<u64> = 0x0000_0100_0000_0000..0x0000_0100_2FFF_F000;

/// Sealed `PROT_RX` stub DLL region (`kernel32.dll` / `ntdll.dll` / `msvcrt.dll` trampolines and entry wrapper).
pub const STUB_DLL_RANGE: core::ops::Range<u64> = 0x0000_0100_3000_0000..0x0000_0100_3010_0000;

/// Maximum stub DLL code size inside `STUB_DLL_RANGE` (`64 KiB`).
pub const STUB_CODE_MAX: usize = 64 * 1024;

/// Writable synthetic DLL data page (`4 KiB`, `PROT_RW`, inside `STUB_DLL_RANGE`) for `msvcrt.dll` data exports.
pub const STUB_DLL_DATA_VA: u64 = 0x0000_0100_3008_0000;
pub const STUB_DATA_COMMODE: u64 = STUB_DLL_DATA_VA + 0x000;
pub const STUB_DATA_FMODE: u64 = STUB_DLL_DATA_VA + 0x008;
pub const STUB_DATA_ARGC: u64 = STUB_DLL_DATA_VA + 0x010;
pub const STUB_DATA_ARGV: u64 = STUB_DLL_DATA_VA + 0x018;
pub const STUB_DATA_INITENV: u64 = STUB_DLL_DATA_VA + 0x020;
pub const STUB_DATA_ENVIRON: u64 = STUB_DLL_DATA_VA + 0x028;
pub const STUB_DATA_ERRNO: u64 = STUB_DLL_DATA_VA + 0x030;
pub const STUB_DATA_TLS_PTR: u64 = STUB_DLL_DATA_VA + 0x040;
pub const STUB_DATA_TLS_BLK: u64 = STUB_DLL_DATA_VA + 0x080;
pub const STUB_DATA_LCONV: u64 = STUB_DLL_DATA_VA + 0x0C0;
pub const STUB_DATA_STRERROR: u64 = STUB_DLL_DATA_VA + 0x180;
pub const STUB_DATA_IOB: u64 = STUB_DLL_DATA_VA + 0x200;

/// Writable TEB page (`4 KiB`, bound to `GS` via `fproc_set_tls(1, TEB_VA)`).
pub const TEB_VA: u64 = 0x0000_0100_3010_0000;

/// Read-only PEB + RTL_USER_PROCESS_PARAMETERS + UTF-16LE/ANSI CommandLine page (`4 KiB`, sealed `PROT_R`).
pub const PEB_VA: u64 = 0x0000_0100_3010_1000;

/// Read-only UTF-16LE NUL-terminated command line inside `PEB_VA`.
pub const CMDLINE_VA: u64 = PEB_VA + 0x200;

/// Read-only ANSI/UTF-8 NUL-terminated command line inside `PEB_VA`.
pub const CMDLINE_A_VA: u64 = PEB_VA + 0x800;

/// Read-only environment block (`8 KiB`, sealed `PROT_R`): page 0 is UTF-16LE double-NUL, page 1 is ANSI `envp`/`argv`.
pub const ENV_VA: u64 = 0x0000_0100_3010_2000;
pub const ENV_A_VA: u64 = ENV_VA + 0x1000;
pub const ENV_LEN: u64 = 0x2000;

/// Dynamic guest allocation area (`ProcessHeap` + `VirtualAlloc`).
pub const WIN_ALLOC_AREA: core::ops::Range<u64> = 0x0000_0100_3020_0000..0x0000_0100_3FE0_0000;

/// Contiguous `ProcessHeap` backing range (`32 MiB` virtual span, grows contiguously so `foreign.rs` uses 1 range).
pub const HEAP_BASE: u64 = 0x0000_0100_3020_0000;
pub const HEAP_LIMIT: u64 = 0x0000_0100_3220_0000;

/// `VirtualAlloc` reservation and commit range (`64 KiB` reservation granularity, disjoint from `ProcessHeap`).
pub const VALLOC_BASE: u64 = 0x0000_0100_3220_0000;
pub const VALLOC_LIMIT: u64 = 0x0000_0100_3FE0_0000;

/// Guest stack top (`1 MiB` stack below `STACK_TOP` with a `4 KiB` unmapped guard page below).
pub const STACK_TOP: u64 = 0x0000_0100_3FFF_F000;
pub const STACK_LEN: u64 = 1 << 20;

/// Synthetic handle returned by `GetProcessHeap()` and stored in `PEB + 0x30`.
pub const PROCESS_HEAP_HANDLE: u64 = 0x0001_0000;
