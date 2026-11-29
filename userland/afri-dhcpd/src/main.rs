//! Ring-3 LAN/VLAN DHCPv4 & SLAAC RA daemon (`userland/afri-dhcpd`, AFR-0001 7.9).
//! Runs strictly in CPL 3 holding ONLY `Grant::LanDhcpRa`: zero WAN access, zero ambient VFS access.

#![no_std]
#![no_main]

use afri_dhcp_proto::{
    build_router_advertisement, derive_vlan_slaac_prefix, LeaseTable, RaConfig, DHCPACK, DHCPOFFER,
    MAX_DHCP_REPLY, VLAN_GUEST, VLAN_IOT, VLAN_LAN,
};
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
const SYS_CLOCK_MONOTONIC: u64 = 79;
const SYS_TCP_LISTEN: u64 = 80;
const SYS_UDP_BIND: u64 = 82;
const SYS_UDP_RECV_FROM: u64 = 83;
const SYS_UDP_SEND_TO: u64 = 84;
const SYS_LAN_RA_SEND: u64 = 87;
const SYS_LAN_PD_GET: u64 = 88;

const E_PERM: i64 = -1;
const E_WOULDBLOCK: i64 = -7;
const E_CANCELED: i64 = -10;

const H_NET: u64 = 0;
const RECV_POLL_MS: u64 = 1_000;

#[inline(always)]
fn sys5(n: u64, a: u64, b: u64, c: u64, d: u64, e: u64) -> i64 {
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
            in("r9") 0u64,
            options(nostack)
        );
    }
    r as i64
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

fn put_u32(mut v: u32) {
    let mut tmp = [0u8; 10];
    let mut n = 0usize;
    if v == 0 {
        puts(b"0");
        return;
    }
    while v > 0 {
        tmp[n] = b'0' + (v % 10) as u8;
        v /= 10;
        n += 1;
    }
    while n > 0 {
        n -= 1;
        let _ = sys5(SYS_PUTC, tmp[n] as u64, 0, 0, 0, 0);
    }
}

fn put_ipv4(ip: [u8; 4]) {
    for (i, &b) in ip.iter().enumerate() {
        if i > 0 {
            puts(b".");
        }
        put_u32(b as u32);
    }
}

fn maybe_advertise_ra(last_pd: &mut [u8; 16], last_pd_len: &mut u8, last_adv_s: &mut u32, now_s: u32) {
    let mut pd = [0u8; 24];
    if sys5(SYS_LAN_PD_GET, H_NET, pd.as_mut_ptr() as u64, 0, 0, 0) != 0 {
        return;
    }
    let pd_len = pd[16];
    let active = pd[17];
    if active == 0 || pd_len == 0 || pd_len > 64 {
        return;
    }
    let mut prefix = [0u8; 16];
    prefix.copy_from_slice(&pd[..16]);
    let changed = prefix != *last_pd || pd_len != *last_pd_len;
    if !changed && now_s.saturating_sub(*last_adv_s) < 5 {
        return;
    }
    *last_pd = prefix;
    *last_pd_len = pd_len;
    *last_adv_s = now_s;

    let mut ra = [0u8; 128];
    for &vid in &[VLAN_LAN, VLAN_GUEST, VLAN_IOT] {
        let Some(pfx64) = derive_vlan_slaac_prefix(&prefix, pd_len, vid) else {
            continue;
        };
        let mut rdns = pfx64;
        rdns[15] = 1;
        let cfg = RaConfig {
            router_mac: [0x02, 0xAF, 0x50, 0x00, 0x00, vid as u8],
            prefix: pfx64,
            prefix_len: 64,
            rdnss: Some(rdns),
            router_lifetime_s: 1800,
            valid_lifetime_s: 86400,
            preferred_lifetime_s: 14400,
        };
        if let Some(rlen) = build_router_advertisement(&cfg, &mut ra) {
            if sys5(SYS_LAN_RA_SEND, H_NET, vid as u64, ra.as_ptr() as u64, rlen as u64, 0) == 0 && changed {
                puts(b"[afri-dhcpd] ra vlan=");
                put_u32(vid as u32);
                puts(b" /64 advertised\n");
            }
        }
    }
}

#[no_mangle]
pub extern "C" fn rust_main() -> ! {
    // Capability confinement proof: WAN dial, DNS, TCP listen, and non-67 UDP bind must return E_PERM.
    let wan_ip = u32::from_be_bytes([93, 184, 216, 34]) as u64;
    let dial_r = sys5(SYS_TCP_DIAL, H_NET, wan_ip, 80, 100, 0);
    let dns_name = b"example.com";
    let dns_r = sys5(SYS_DNS_A, H_NET, dns_name.as_ptr() as u64, dns_name.len() as u64, 100, 0);
    let tcp_r = sys5(SYS_TCP_LISTEN, H_NET, 80, 4, 0, 0);
    let bad_udp_r = sys5(SYS_UDP_BIND, H_NET, 53, 0, 0, 0);

    let udp_h = sys5(SYS_UDP_BIND, H_NET, 67, 0, 0, 0);
    if udp_h < 0 {
        puts(b"[afri-dhcpd] bind udp:67 failed\n");
        exit(1);
    }

    // Outbound UDP to WAN IP or non-68/546 port MUST fail with E_PERM under Grant::LanDhcpRa.
    let wan_udp_addr: [u8; 8] = [93, 184, 216, 34, 0, 68, 0, 0];
    let bad_port_addr: [u8; 8] = [192, 168, 50, 10, 0, 53, 0, 0];
    let probe = b"dhcp-probe";
    let wan_send_r = sys5(
        SYS_UDP_SEND_TO,
        udp_h as u64,
        probe.as_ptr() as u64,
        probe.len() as u64,
        wan_udp_addr.as_ptr() as u64,
        0,
    );
    let port_send_r = sys5(
        SYS_UDP_SEND_TO,
        udp_h as u64,
        probe.as_ptr() as u64,
        probe.len() as u64,
        bad_port_addr.as_ptr() as u64,
        0,
    );

    if dial_r == E_PERM
        && dns_r == E_PERM
        && tcp_r == E_PERM
        && bad_udp_r == E_PERM
        && wan_send_r == E_PERM
        && port_send_r == E_PERM
    {
        puts(b"[afri-dhcpd] capability isolation verified E_PERM\n");
    } else {
        puts(b"[afri-dhcpd] capability isolation check FAILED\n");
        let _ = sys5(SYS_TCP_CLOSE, udp_h as u64, 0, 0, 0, 0);
        exit(2);
    }

    puts(b"[afri-dhcpd] listening udp:67 (Grant::LanDhcpRa)\n");

    let mut table = LeaseTable::new();
    let mut rx = [0u8; 512];
    let mut tx = [0u8; MAX_DHCP_REPLY];
    let mut peer = [0u8; 8];
    let mut last_pd = [0u8; 16];
    let mut last_pd_len = 0u8;
    let mut last_adv_s = 0u32;

    loop {
        let now_s = (sys5(SYS_CLOCK_MONOTONIC, 0, 0, 0, 0, 0) as u64 / 1_000_000_000) as u32;
        maybe_advertise_ra(&mut last_pd, &mut last_pd_len, &mut last_adv_s, now_s);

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
        let vlan_id = u16::from_be_bytes([peer[6], peer[7]]);
        let now_s = (sys5(SYS_CLOCK_MONOTONIC, 0, 0, 0, 0, 0) as u64 / 1_000_000_000) as u32;
        if let Some(meta) = table.process_packet(vlan_id, &rx[..n], now_s, &mut tx) {
            let mut dst = [0u8; 8];
            dst[..4].copy_from_slice(&meta.dst_ip);
            dst[4..6].copy_from_slice(&68u16.to_be_bytes());
            dst[6..8].copy_from_slice(&vlan_id.to_be_bytes());
            let _ = sys5(
                SYS_UDP_SEND_TO,
                udp_h as u64,
                tx.as_ptr() as u64,
                meta.len as u64,
                dst.as_ptr() as u64,
                0,
            );
            if meta.msg_type == DHCPOFFER || meta.msg_type == DHCPACK {
                puts(if meta.msg_type == DHCPOFFER {
                    b"[afri-dhcpd] offer vlan="
                } else {
                    b"[afri-dhcpd] ack vlan="
                });
                put_u32(meta.vlan_id as u32);
                puts(b" ip=");
                put_ipv4(meta.yiaddr);
                puts(b"\n");
            }
        }
    }

    let _ = sys5(SYS_TCP_CLOSE, udp_h as u64, 0, 0, 0, 0);
    puts(b"[afri-dhcpd] exit 0\n");
    exit(0);
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(1);
}
