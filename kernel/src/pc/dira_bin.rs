// Written by scripts/build-dira.sh: do not edit. Suite dira-bin rebuilds the program and compares.
/// SHA-256 of dira-x86_64.bin; the kernel starts no other bytes.
pub const DIRA_SHA256: [u8; 32] = [0x0c,0x32,0xce,0xca,0xb1,0x32,0x47,0x2b,0x32,0xc9,0x3a,0xfc,0x4a,0x2e,0xc8,0x64,0x1a,0xcb,0x3a,0xf7,0x98,0x20,0x8c,0x86,0xe3,0x63,0xdc,0xb6,0x68,0xa9,0xbe,0xfe,];
/// The program's size in bytes.
pub const DIRA_BYTES: usize = 758428;
/// SHA-256 of the source it was built from (userland/dira and the eight parsers in kernel/src/dira).
pub const DIRA_SOURCE: &str = "b770c4ae7c72fa164042bc510d4dfe00a13a259b3a08f2390cba9df6788fae89";
/// The toolchain that built it.
pub const DIRA_TOOLCHAIN: &str = "rustc 1.97.1 (8bab26f4f 2026-07-14)";
