// Build script for daraja-win: passes linker-x86_64.ld when building for bare-metal x86_64-unknown-none.
// Written from Microsoft Learn PE/COFF & AfriSovera userland build conventions (clean-room).
use std::path::PathBuf;

fn main() {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("none") {
        println!("cargo:rustc-link-arg-bins=-T{}", dir.join("linker-x86_64.ld").display());
    }
    println!("cargo:rerun-if-changed=linker-x86_64.ld");
    println!("cargo:rerun-if-changed=build.rs");
}
