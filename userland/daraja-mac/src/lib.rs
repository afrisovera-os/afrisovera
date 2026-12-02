//! daraja-mac: clean-room macOS Mach-O bridge library for AfriSovera OS (AFR-0001 section 7.11, Daraja stage M1).
//!
//! Written strictly from published Mach-O structure documentation, System V AMD64 ABI conventions, and POSIX / BSD
//! manual pages. Zero Darling, GNUstep, XNU, APSL, or disassembled Apple binary code.

#![no_std]
#![forbid(unsafe_code)]

pub mod bundle;
pub mod calls;
pub mod cpio;
pub mod crt;
pub mod env;
pub mod fs;
pub mod mem;

pub use afri_macho;

/// Allowed VA range for guest Mach-O segments (`0x100_0000_0000..0x100_2FFF_F000`).
pub const MACHO_AREA: core::ops::Range<u64> = 0x0000_0100_0000_0000..0x0000_0100_2FFF_F000;

/// Sealed `PROT_RX` synthetic `libSystem.B.dylib` trampoline range.
pub const STUB_DYLIB_RANGE: core::ops::Range<u64> = 0x0000_0100_3000_0000..0x0000_0100_3010_0000;

/// Maximum stub dylib code size inside `STUB_DYLIB_RANGE` (`64 KiB`).
pub const STUB_CODE_MAX: usize = 64 * 1024;

/// Writable synthetic `libSystem` data page (`4 KiB`, `PROT_RW`, inside `STUB_DYLIB_RANGE`).
pub const STUB_DATA_VA: u64 = 0x0000_0100_3008_0000;
pub const STUB_DATA_GUARD: u64 = STUB_DATA_VA + 0x000;
pub const STUB_DATA_STDINP: u64 = STUB_DATA_VA + 0x008;
pub const STUB_DATA_STDOUTP: u64 = STUB_DATA_VA + 0x010;
pub const STUB_DATA_STDERRP: u64 = STUB_DATA_VA + 0x018;
pub const STUB_DATA_ERRNO: u64 = STUB_DATA_VA + 0x020;
pub const STUB_DATA_FILE: u64 = STUB_DATA_VA + 0x080;

/// Read-only guest `argv` / `envp` / `apple` block (`8 KiB`, `PROT_R`).
pub const ENV_VA: u64 = 0x0000_0100_3010_0000;
pub const ENV_LEN: u64 = 0x2000;

/// Dynamic guest allocation area (`malloc` heap + `mmap` anonymous region).
pub const MAC_ALLOC_AREA: core::ops::Range<u64> = 0x0000_0100_3020_0000..0x0000_0100_3FE0_0000;

/// Contiguous guest `malloc` heap range (`32 MiB` virtual span).
pub const HEAP_BASE: u64 = 0x0000_0100_3020_0000;
pub const HEAP_LIMIT: u64 = 0x0000_0100_3220_0000;

/// Guest anonymous `mmap` allocation range (`64 KiB`-aligned regions, disjoint from heap).
pub const MMAP_BASE: u64 = 0x0000_0100_3220_0000;
pub const MMAP_LIMIT: u64 = 0x0000_0100_3FE0_0000;

/// Guest stack (`1 MiB` stack below `STACK_TOP` with guard page below).
pub const STACK_TOP: u64 = 0x0000_0100_3FFF_F000;
pub const STACK_LEN: u64 = 1 << 20;
