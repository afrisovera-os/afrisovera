//! Clean-room POSIX `argc` / `argv` / `envp` / `apple` builder & `getenv` lookup for `daraja-mac`.

use crate::ENV_VA;

pub const MAX_ARGS: usize = 63;
pub const MAX_ENV: usize = 63;

#[derive(Clone, Copy)]
pub struct EnvLayout {
    pub argc: u64,
    pub argv_va: u64,
    pub envp_va: u64,
    pub apple_va: u64,
}

pub fn build(
    env_raw: Option<&[u8]>,
    argv_raw: &[u8],
    page0: &mut [u8; 4096],
    page1: &mut [u8; 4096],
) -> EnvLayout {
    page0.fill(0);
    page1.fill(0);

    // page0 stores NUL-terminated UTF-8 strings for env and argv.
    // page1 stores pointer tables: envp at +0x000, argv at +0x400, apple [NULL] at +0x800.
    const ENVP_OFF: usize = 0x000;
    const ARGV_OFF: usize = 0x400;
    const APPLE_OFF: usize = 0x800;

    let mut s = 0usize;
    let mut env_n = 0usize;

    if let Some(raw) = env_raw {
        for line in raw.split(|&b| b == b'\n' || b == 0) {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.is_empty() || !line.contains(&b'=') || env_n >= MAX_ENV {
                continue;
            }
            if s + line.len() + 1 > 4096 {
                break;
            }
            let ptr_va = ENV_VA + s as u64;
            page0[s..s + line.len()].copy_from_slice(line);
            page0[s + line.len()] = 0;
            s += line.len() + 1;
            let slot = ENVP_OFF + env_n * 8;
            page1[slot..slot + 8].copy_from_slice(&ptr_va.to_le_bytes());
            env_n += 1;
        }
    }

    let mut argc = 0usize;
    for arg in argv_raw.split(|&b| b == 0).filter(|a| !a.is_empty()) {
        if argc >= MAX_ARGS || s + arg.len() + 1 > 4096 {
            break;
        }
        let ptr_va = ENV_VA + s as u64;
        page0[s..s + arg.len()].copy_from_slice(arg);
        page0[s + arg.len()] = 0;
        s += arg.len() + 1;
        let slot = ARGV_OFF + argc * 8;
        page1[slot..slot + 8].copy_from_slice(&ptr_va.to_le_bytes());
        argc += 1;
    }

    EnvLayout {
        argc: argc as u64,
        argv_va: ENV_VA + 4096 + ARGV_OFF as u64,
        envp_va: ENV_VA + 4096 + ENVP_OFF as u64,
        apple_va: ENV_VA + 4096 + APPLE_OFF as u64,
    }
}

/// Case-sensitive POSIX `getenv` over `page0` / `page1` returning VA of value inside `ENV_VA`.
pub fn lookup_va(page0: &[u8; 4096], page1: &[u8; 4096], key: &[u8]) -> u64 {
    if key.is_empty() || key.contains(&b'=') {
        return 0;
    }
    for i in 0..MAX_ENV {
        let slot = i * 8;
        let ptr = u64::from_le_bytes(page1[slot..slot + 8].try_into().unwrap_or([0; 8]));
        if ptr == 0 {
            break;
        }
        if ptr < ENV_VA || ptr >= ENV_VA + 4096 {
            continue;
        }
        let off = (ptr - ENV_VA) as usize;
        let tail = &page0[off..];
        let Some(end) = tail.iter().position(|&b| b == 0) else { continue };
        let entry = &tail[..end];
        if let Some(eq) = entry.iter().position(|&b| b == b'=') {
            if &entry[..eq] == key {
                return ENV_VA + (off + eq + 1) as u64;
            }
        }
    }
    0
}
