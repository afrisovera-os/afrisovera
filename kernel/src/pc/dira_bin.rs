// Written by scripts/build-dira.sh: do not edit. Suite dira-bin rebuilds the program and compares.
/// SHA-256 of dira-x86_64.bin; the kernel starts no other bytes.
pub const DIRA_SHA256: [u8; 32] = [0xfe,0x51,0x83,0x70,0x45,0x9f,0xa5,0xb1,0x55,0xf0,0x63,0x8c,0x7d,0x30,0x41,0x53,0x72,0x23,0x4c,0xa8,0x72,0x6e,0x2d,0xdf,0x79,0x1b,0xff,0x3d,0x9c,0x37,0x28,0x7e,];
/// The program's size in bytes.
pub const DIRA_BYTES: usize = 1018676;
/// SHA-256 of the source it was built from (userland/dira and the eight parsers in kernel/src/dira).
pub const DIRA_SOURCE: &str = "984a2ad48fd7b35f40cc1b35e8cd12fdf38ac9e7dec08633604382d87037cc0f";
/// The toolchain that built it.
pub const DIRA_TOOLCHAIN: &str = "rustc 1.97.1 (8bab26f4f 2026-07-14)";
