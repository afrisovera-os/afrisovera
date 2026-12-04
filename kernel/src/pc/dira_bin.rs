// Written by scripts/build-dira.sh: do not edit. Suite dira-bin rebuilds the program and compares.
/// SHA-256 of dira-x86_64.bin; the kernel starts no other bytes.
pub const DIRA_SHA256: [u8; 32] = [0x8c,0xb3,0xac,0x7e,0xef,0xed,0xdd,0x7d,0xdb,0x5f,0xc7,0x04,0x9f,0x0f,0xf9,0x8b,0x08,0x36,0x83,0x23,0x50,0x4e,0x65,0x05,0x5e,0x23,0x14,0xef,0x21,0xba,0xfd,0x69,];
/// The program's size in bytes.
pub const DIRA_BYTES: usize = 1028932;
/// SHA-256 of the source it was built from (userland/dira and the eight parsers in kernel/src/dira).
pub const DIRA_SOURCE: &str = "de88a8f2fd38d300ebf76721af2dcc19530278a27022d8bf975924812d98ce09";
/// The toolchain that built it.
pub const DIRA_TOOLCHAIN: &str = "rustc 1.97.1 (8bab26f4f 2026-07-14)";
