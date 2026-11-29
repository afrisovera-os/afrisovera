//! The Windows bridge binary (`daraja-win`): built only for bare-metal `x86_64-unknown-none`.
//! Written from Microsoft Learn PE/COFF, x64 ABI, and Win32 API specifications (clean-room).
#![cfg_attr(target_os = "none", no_std, no_main)]

#[cfg(target_os = "none")]
mod bridge;
#[cfg(target_os = "none")]
mod sys;

#[cfg(not(target_os = "none"))]
fn main() {}
