// Written by scripts/build-dira.sh: do not edit. Suite dira-bin rebuilds the program and compares.
/// SHA-256 of dira-x86_64.bin; the kernel starts no other bytes.
pub const DIRA_SHA256: [u8; 32] = [0x60,0x94,0xf3,0x4c,0xcb,0x9b,0x96,0x94,0x3f,0x6c,0x5d,0x10,0xd8,0xf9,0x76,0x62,0x3e,0x39,0xc3,0x36,0x2c,0x17,0x43,0xfa,0xf9,0x97,0x8b,0xc3,0x05,0x55,0xd1,0xe1,];
/// The program's size in bytes.
pub const DIRA_BYTES: usize = 794116;
/// SHA-256 of the source it was built from (userland/dira and the three parsers in kernel/src/dira).
pub const DIRA_SOURCE: &str = "26831245f23f122020bdbcc00e9b892c7735612a211f8aa1cabbe04f56cd2694";
/// The toolchain that built it.
pub const DIRA_TOOLCHAIN: &str = "rustc 1.97.1 (8bab26f4f 2026-07-14)";
