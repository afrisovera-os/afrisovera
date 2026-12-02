// Written by scripts/build-dira.sh: do not edit. Suite dira-bin rebuilds the program and compares.
/// SHA-256 of dira-x86_64.bin; the kernel starts no other bytes.
pub const DIRA_SHA256: [u8; 32] = [0x46,0x2c,0x16,0x82,0x73,0x9f,0x8e,0x0e,0x79,0x0f,0xc4,0x32,0xad,0x9d,0x58,0x0a,0x15,0xff,0xe1,0x28,0x52,0x7b,0x04,0x7a,0xbd,0xe0,0x4f,0xd1,0x56,0x17,0x37,0x48,];
/// The program's size in bytes.
pub const DIRA_BYTES: usize = 864692;
/// SHA-256 of the source it was built from (userland/dira and the six parsers in kernel/src/dira).
pub const DIRA_SOURCE: &str = "7c2aedff439769179c88e4f69f0bedc679aa038ec23aa1363028b4a8280af38f";
/// The toolchain that built it.
pub const DIRA_TOOLCHAIN: &str = "rustc 1.97.1 (8bab26f4f 2026-07-14)";
