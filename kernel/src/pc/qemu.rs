//! "Power off when done" — only when the emulator asks for it.
//!
//! A test boot should end itself; a real PC must keep its screen up. The signal is a
//! file in QEMU's firmware-config device (`fw_cfg`, I/O ports 0x510/0x511 on x86 — the
//! port-I/O twin of the ARM kernel's `fwcfg.rs`): the test passes
//! `-fw_cfg name=opt/afrisovera/poweroff,string=1`. A real PC has no fw_cfg, the
//! signature read fails, and nothing happens.

use crate::cpu::{inb, outw};

const SELECTOR: u16 = 0x510;
const DATA: u16 = 0x511;
const KEY_SIGNATURE: u16 = 0x0000;
const KEY_FILE_DIR: u16 = 0x0019;

fn read(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        // SAFETY: the fw_cfg data port, only read after the signature matched.
        *b = unsafe { inb(DATA) };
    }
}

fn present() -> bool {
    // SAFETY: selects the signature item; on a machine without fw_cfg the write goes
    // nowhere and the reads return 0xFF, which cannot spell "QEMU".
    unsafe { outw(SELECTOR, KEY_SIGNATURE) };
    let mut sig = [0u8; 4];
    read(&mut sig);
    &sig == b"QEMU"
}

/// True when running under QEMU (`fw_cfg` signature matches); false on bare-metal PCs.
pub fn is_qemu() -> bool {
    present()
}

#[cfg(feature = "release")]
#[inline]
fn is_test_rig_fw_cfg(name: &[u8]) -> bool {
    name.starts_with(b"opt/afrisovera/")
}

/// True when this boot runs under QEMU AND the test asked for `opt/afrisovera/<name>`.
pub fn fw_cfg_file(name: &[u8]) -> bool {
    #[cfg(feature = "release")]
    if is_test_rig_fw_cfg(name) {
        return false;
    }
    if !present() {
        return false;
    }
    // SAFETY: fw_cfg is present (signature matched); select the file directory.
    unsafe { outw(SELECTOR, KEY_FILE_DIR) };
    let mut n = [0u8; 4];
    read(&mut n);
    let count = u32::from_be_bytes(n);
    for _ in 0..count.min(256) {
        let mut e = [0u8; 64]; // u32 size, u16 select, u16 reserved, char name[56]
        read(&mut e);
        let nm = &e[8..];
        let len = nm.iter().position(|&c| c == 0).unwrap_or(nm.len());
        if &nm[..len] == name {
            return true;
        }
    }
    false
}

/// Read a named fw_cfg file into `out`, returning the bytes copied (clamped to `out.len()`).
pub fn fw_cfg_read_file(name: &[u8], out: &mut [u8]) -> Option<usize> {
    #[cfg(feature = "release")]
    if is_test_rig_fw_cfg(name) {
        return None;
    }
    if !present() || out.is_empty() {
        return None;
    }
    // SAFETY: fw_cfg is present (signature matched); read directory then item.
    unsafe { outw(SELECTOR, KEY_FILE_DIR) };
    let mut n = [0u8; 4];
    read(&mut n);
    let count = u32::from_be_bytes(n);
    for _ in 0..count.min(256) {
        let mut e = [0u8; 64];
        read(&mut e);
        let size = u32::from_be_bytes([e[0], e[1], e[2], e[3]]) as usize;
        let sel = u16::from_be_bytes([e[4], e[5]]);
        let nm = &e[8..];
        let len = nm.iter().position(|&c| c == 0).unwrap_or(nm.len());
        if &nm[..len] == name {
            let take = size.min(out.len());
            // SAFETY: fw_cfg is present and `sel` is valid from directory.
            unsafe { outw(SELECTOR, sel) };
            read(&mut out[..take]);
            return Some(take);
        }
    }
    None
}

/// Read a named fw_cfg file into a newly allocated vector (up to `max_bytes`), returning `None` if absent or too large.
pub fn fw_cfg_read_vec(name: &[u8], max_bytes: usize) -> Option<alloc::vec::Vec<u8>> {
    #[cfg(feature = "release")]
    if is_test_rig_fw_cfg(name) {
        return None;
    }
    if !present() || max_bytes == 0 {
        return None;
    }
    // SAFETY: fw_cfg is present (signature matched); read directory then item.
    unsafe { outw(SELECTOR, KEY_FILE_DIR) };
    let mut n = [0u8; 4];
    read(&mut n);
    let count = u32::from_be_bytes(n);
    for _ in 0..count.min(256) {
        let mut e = [0u8; 64];
        read(&mut e);
        let size = u32::from_be_bytes([e[0], e[1], e[2], e[3]]) as usize;
        let sel = u16::from_be_bytes([e[4], e[5]]);
        let nm = &e[8..];
        let len = nm.iter().position(|&c| c == 0).unwrap_or(nm.len());
        if &nm[..len] == name {
            if size == 0 || size > max_bytes {
                return None;
            }
            let mut out = alloc::vec![0u8; size];
            // SAFETY: fw_cfg is present and `sel` is valid from directory.
            unsafe { outw(SELECTOR, sel) };
            read(&mut out);
            return Some(out);
        }
    }
    None
}

/// Stream a named fw_cfg file (up to `max_bytes`) in 4 KiB stack chunks without kernel heap allocation.
/// Returns `None` if absent/oversized, `Some(true)` if all chunks succeeded, or `Some(false)` on sink error.
pub fn fw_cfg_stream_chunks<F>(name: &[u8], max_bytes: usize, mut f: F) -> Option<bool>
where
    F: FnMut(u64, &[u8]) -> bool,
{
    #[cfg(feature = "release")]
    if is_test_rig_fw_cfg(name) {
        return None;
    }
    if !present() || max_bytes == 0 {
        return None;
    }
    // SAFETY: fw_cfg is present (signature matched); read directory then stream item.
    unsafe { outw(SELECTOR, KEY_FILE_DIR) };
    let mut n = [0u8; 4];
    read(&mut n);
    let count = u32::from_be_bytes(n);
    for _ in 0..count.min(256) {
        let mut e = [0u8; 64];
        read(&mut e);
        let size = u32::from_be_bytes([e[0], e[1], e[2], e[3]]) as usize;
        let sel = u16::from_be_bytes([e[4], e[5]]);
        let nm = &e[8..];
        let len = nm.iter().position(|&c| c == 0).unwrap_or(nm.len());
        if &nm[..len] == name {
            if size == 0 || size > max_bytes {
                return None;
            }
            // SAFETY: fw_cfg is present and `sel` is valid from directory.
            unsafe { outw(SELECTOR, sel) };
            let mut buf = [0u8; 4096];
            let mut off = 0usize;
            let mut ok = true;
            while off < size {
                let take = (size - off).min(buf.len());
                read(&mut buf[..take]);
                if ok && !f(off as u64, &buf[..take]) {
                    ok = false;
                }
                off += take;
            }
            crate::drbg::wipe(&mut buf);
            return Some(ok);
        }
    }
    None
}

/// Read fw_cfg item `key` into `out` (the PC shell's `fwcfg` command). False, with `out`
/// untouched, when there is no fw_cfg device (not running under QEMU).
pub fn fw_cfg_read(key: u16, out: &mut [u8]) -> bool {
    if !present() {
        return false;
    }
    // SAFETY: fw_cfg is present (signature matched); select the item, then read it.
    unsafe { outw(SELECTOR, key) };
    read(out);
    true
}
