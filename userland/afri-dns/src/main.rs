//! Ring-3 authoritative-only UDP DNS daemon (`userland/afri-dns`, AFR-0001 7.9).
//! Runs strictly in CPL 3 with inbound-only `Grant::Net` (`classes == 0`, `udp_port: 53`)
//! and read-only `Grant::VfsScope` handle `1` (`Zones`). Zero open resolver behavior.

#![no_std]
#![no_main]

use afri_dns_proto::{handle_query, ZoneStore, MAX_DNS_UDP};
use core::arch::{asm, global_asm};
use core::panic::PanicInfo;

global_asm!(
    r#"
.section .text.entry
.global _start
_start:
    jmp rust_main
"#
);

const SYS_EXIT: u64 = 0;
const SYS_PUTC: u64 = 11;
const SYS_TCP_DIAL: u64 = 72;
const SYS_TCP_CLOSE: u64 = 75;
const SYS_DNS_A: u64 = 76;
const SYS_TCP_LISTEN: u64 = 80;
const SYS_UDP_BIND: u64 = 82;
const SYS_UDP_RECV_FROM: u64 = 83;
const SYS_UDP_SEND_TO: u64 = 84;
const SYS_VFS_STAT: u64 = 85;
const SYS_VFS_READ: u64 = 86;

const E_PERM: i64 = -1;
const E_WOULDBLOCK: i64 = -7;
const E_CANCELED: i64 = -10;

const H_NET: u64 = 0;
const H_ZONES: u64 = 1;

const RECV_POLL_MS: u64 = 2_000;

#[inline(always)]
fn sys6(n: u64, a: u64, b: u64, c: u64, d: u64, e: u64, f: u64) -> i64 {
    let r: u64;
    // SAFETY: Mansa `int 0x80` syscall gate; kernel preserves non-rax registers.
    unsafe {
        asm!(
            "int 0x80",
            inlateout("rax") n => r,
            in("rdi") a,
            in("rsi") b,
            in("rdx") c,
            in("rcx") d,
            in("r8") e,
            in("r9") f,
            options(nostack)
        );
    }
    r as i64
}

fn sys5(n: u64, a: u64, b: u64, c: u64, d: u64, e: u64) -> i64 {
    sys6(n, a, b, c, d, e, 0)
}

fn exit(code: u64) -> ! {
    let _ = sys5(SYS_EXIT, code, 0, 0, 0, 0);
    loop {
        core::hint::spin_loop();
    }
}

fn puts(s: &[u8]) {
    for &b in s {
        let _ = sys5(SYS_PUTC, b as u64, 0, 0, 0, 0);
    }
}

#[inline(never)]
fn load_zone(zone: &mut ZoneStore) -> bool {
    let name = b"afrisovera.local";
    let mut size: u64 = 0;
    if sys5(
        SYS_VFS_STAT,
        H_ZONES,
        name.as_ptr() as u64,
        name.len() as u64,
        (&mut size as *mut u64) as u64,
        0,
    ) < 0
    {
        return false;
    }
    let mut buf = [0u8; 4096];
    let want = (size as usize).min(buf.len());
    if want == 0 {
        return false;
    }
    let mut got_total = 0usize;
    while got_total < want {
        let r = sys6(
            SYS_VFS_READ,
            H_ZONES,
            name.as_ptr() as u64,
            name.len() as u64,
            got_total as u64,
            buf[got_total..].as_mut_ptr() as u64,
            (want - got_total) as u64,
        );
        if r <= 0 {
            break;
        }
        got_total += r as usize;
    }
    if got_total == 0 {
        return false;
    }
    zone.parse_text(&buf[..got_total]);
    !zone.origin_bytes().is_empty()
}

#[no_mangle]
pub extern "C" fn rust_main() -> ! {
    // Capability isolation proof: outbound dial, arbitrary DNS lookup, unauthorized TCP/UDP ports fail E_PERM.
    let gw = u32::from_be_bytes([10, 0, 2, 2]) as u64;
    let dial_r = sys5(SYS_TCP_DIAL, H_NET, gw, 80, 100, 0);
    let dns_name = b"example.com";
    let dns_r = sys5(SYS_DNS_A, H_NET, dns_name.as_ptr() as u64, dns_name.len() as u64, 100, 0);
    let tcp_r = sys5(SYS_TCP_LISTEN, H_NET, 80, 4, 0, 0);
    let bad_udp_r = sys5(SYS_UDP_BIND, H_NET, 5353, 0, 0, 0);
    if dial_r == E_PERM && dns_r == E_PERM && tcp_r == E_PERM && bad_udp_r == E_PERM {
        puts(b"[afri-dns] outbound dial refused E_PERM\n");
    } else {
        puts(b"[afri-dns] capability check FAILED\n");
        exit(2);
    }

    let mut zone = ZoneStore::new();
    if !load_zone(&mut zone) {
        puts(b"[afri-dns] zone load failed\n");
        exit(3);
    }

    let udp_h = sys5(SYS_UDP_BIND, H_NET, 53, 0, 0, 0);
    if udp_h < 0 {
        puts(b"[afri-dns] bind udp:53 failed\n");
        exit(1);
    }
    puts(b"[afri-dns] listening udp:53\n");

    let mut rx = [0u8; MAX_DNS_UDP];
    let mut tx = [0u8; MAX_DNS_UDP];
    let mut peer = [0u8; 8];

    loop {
        let n = sys5(
            SYS_UDP_RECV_FROM,
            udp_h as u64,
            rx.as_mut_ptr() as u64,
            rx.len() as u64,
            peer.as_mut_ptr() as u64,
            RECV_POLL_MS,
        );
        if n == E_WOULDBLOCK {
            continue;
        }
        if n == E_CANCELED {
            break;
        }
        if n <= 0 {
            continue;
        }
        let n = (n as usize).min(rx.len());
        if let Some(rlen) = handle_query(&rx[..n], &zone, &mut tx) {
            let _ = sys5(
                SYS_UDP_SEND_TO,
                udp_h as u64,
                tx.as_ptr() as u64,
                rlen as u64,
                peer.as_ptr() as u64,
                0,
            );
        }
    }

    let _ = sys5(SYS_TCP_CLOSE, udp_h as u64, 0, 0, 0, 0);
    puts(b"[afri-dns] exit 0\n");
    exit(0);
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(1);
}
