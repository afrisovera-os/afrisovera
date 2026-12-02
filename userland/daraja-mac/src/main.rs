//! The macOS bridge binary (`daraja-mac`): built only for bare-metal `x86_64-unknown-none`.
//! Written strictly from Apple Mach-O format documentation, System V AMD64 ABI, and POSIX/BSD manuals (clean-room).
#![cfg_attr(target_os = "none", no_std, no_main)]

#[cfg(target_os = "none")]
mod bridge;
#[cfg(target_os = "none")]
mod sys;

#[cfg(not(target_os = "none"))]
fn main() {}
