// Written by scripts/build-dira.sh: do not edit. Suite dira-bin rebuilds the program and compares.
/// SHA-256 of dira-x86_64.bin; the kernel starts no other bytes.
pub const DIRA_SHA256: [u8; 32] = [0x19,0xa1,0x14,0x00,0x3a,0xe9,0xf2,0xba,0x1d,0x45,0x52,0x0c,0x98,0xf4,0xce,0x6f,0x21,0x10,0x6e,0x98,0xc8,0xff,0xec,0xe6,0xac,0xbd,0xc5,0xc0,0x2e,0xf9,0x7e,0x4e,];
/// The program's size in bytes.
pub const DIRA_BYTES: usize = 868100;
/// SHA-256 of the source it was built from (userland/dira and the six parsers in kernel/src/dira).
pub const DIRA_SOURCE: &str = "359d6679ae44be88a6b317fbb787dd9324d2e0d8c2d99547e60ccef421391dee";
/// The toolchain that built it.
pub const DIRA_TOOLCHAIN: &str = "rustc 1.97.1 (8bab26f4f 2026-07-14)";
