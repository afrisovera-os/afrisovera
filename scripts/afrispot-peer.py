#!/usr/bin/env python3
"""Deterministic dual-NIC WAN + 802.1Q LAN/Guest/IoT peer for scripts/pc-afrispot-test.sh.

Supports:
  --selftest
      Offline verification of DHCPv4, 802.1Q VLAN tagging, QinQ builders, DHCPv6 IA_PD /56,
      and ICMPv6 Router Advertisement parsing.
  <portfile> <phase_dir> <done_file> <fail_file>
      Binds 2 TCP wire sockets (eth0 WAN + eth1 LAN/VLAN trunk), writes '<wan_port> <lan_port>'
      to <portfile>, and drives live SC-11b end-to-end checks:
        * AfriLink WAN DHCPv4 + DHCPv6 IA_PD /56 + report receiver (10.0.2.2:7700)
        * Ring-3 afri-dhcpd DHCPv4 leases across LAN (VLAN 0/1), Guest (VLAN 20), IoT (VLAN 30)
        * ICMPv6 SLAAC /64 Router Advertisements on VLAN 0/1, 20, 30
        * Trusted LAN -> WAN SNAT + LAN HTTP :80 / DNS :53 replying from 192.168.50.1 (local_ip)
        * Guest VLAN 20 WAN-only egress + strict LAN/IoT/admin isolation + QinQ drop
        * IoT VLAN 30 Offline default + AllowlistCidrs selective pass while blocking LAN/Guest
"""
import os
import select
import socket
import struct
import sys
import time

WAN_GUEST_MAC = bytes.fromhex("525400120001")
LAN_GUEST_MAC = bytes.fromhex("525400120002")

WAN_SRV_MAC = bytes.fromhex("5255aa000301")
LAN_STA_MAC = bytes.fromhex("025000000010")
GUEST_STA_MAC = bytes.fromhex("025000000020")
GUEST_SPOOF_MAC = bytes.fromhex("02500000002f")
IOT_STA_MAC = bytes.fromhex("025000000030")

WAN_IP = bytes([100, 64, 5, 10])
WAN_MASK = bytes([255, 192, 0, 0])
WAN_GW = bytes([100, 64, 5, 1])
WAN_DNS = bytes([1, 1, 1, 1])
WAN_PEER_IP = bytes([93, 184, 216, 34])
REPORT_IP = bytes([10, 0, 2, 2])
PD_PREFIX = bytes.fromhex("20010db8420000000000000000000000")

LAN_GW_IP = bytes([192, 168, 50, 1])
GUEST_GW_IP = bytes([192, 168, 60, 1])
IOT_GW_IP = bytes([192, 168, 70, 1])

T0 = time.time()


def say(msg):
    print("[%7.3fs] %s" % (time.time() - T0, msg), flush=True)


def csum(b):
    s = 0
    for i in range(0, len(b) - 1, 2):
        s += (b[i] << 8) | b[i + 1]
    if len(b) & 1:
        s += b[-1] << 8
    while s >> 16:
        s = (s & 0xFFFF) + (s >> 16)
    return (~s) & 0xFFFF


def verify_ipv4_cksum(ip_hdr):
    return csum(ip_hdr) == 0


def verify_tcp_cksum(src_ip, dst_ip, tcp_seg):
    pseudo = src_ip + dst_ip + bytes([0, 6]) + struct.pack(">H", len(tcp_seg))
    return csum(pseudo + tcp_seg) == 0


class Wire:
    def __init__(self, sock, name):
        self.s = sock
        self.name = name
        self.s.setblocking(False)
        self.buf = b""

    def drain_frames(self):
        out = []
        while True:
            try:
                chunk = self.s.recv(65536)
                if not chunk:
                    raise EOFError(f"{self.name} closed")
                self.buf += chunk
            except BlockingIOError:
                break
        while len(self.buf) >= 4:
            n = struct.unpack(">I", self.buf[:4])[0]
            if len(self.buf) < 4 + n:
                break
            out.append(self.buf[4:4 + n])
            self.buf = self.buf[4 + n:]
        return out

    def send_frame(self, fr):
        self.s.sendall(struct.pack(">I", len(fr)) + fr)


def add_vlan_tag(fr, vid):
    if vid is None or vid <= 1:
        return fr
    return fr[:12] + struct.pack(">HH", 0x8100, vid & 0x0FFF) + fr[12:]


def strip_vlan_tag(fr):
    """Returns (vid_or_0, untagged_frame, is_qinq)."""
    if len(fr) < 14:
        return (0, fr, False)
    et = struct.unpack(">H", fr[12:14])[0]
    if et == 0x88A8:
        return (0, fr, True)
    if et == 0x8100:
        if len(fr) < 18:
            return (0, fr, True)
        inner_et = struct.unpack(">H", fr[16:18])[0]
        if inner_et in (0x8100, 0x88A8):
            return (0, fr, True)
        vid = struct.unpack(">H", fr[14:16])[0] & 0x0FFF
        return (vid, fr[:12] + fr[16:], False)
    return (0, fr, False)


def build_arp(op, sha, spa, tha, tpa, dst_mac, vid=0):
    fr = (
        dst_mac + sha + b"\x08\x06"
        + struct.pack(">HHBBH", 1, 0x0800, 6, 4, op)
        + sha + spa + tha + tpa
    )
    return add_vlan_tag(fr, vid)


def build_tcp_frame(dst_mac, src_mac, src_ip, dst_ip, sport, dport, seq, ack, flags, payload=b"", vid=0):
    tcp = struct.pack(">HHIIBBHHH", sport, dport, seq & 0xFFFFFFFF, ack & 0xFFFFFFFF, 0x50, flags, 0xFFFF, 0, 0) + payload
    pseudo = src_ip + dst_ip + bytes([0, 6]) + struct.pack(">H", len(tcp))
    ck = csum(pseudo + tcp)
    tcp = tcp[:16] + struct.pack(">H", ck) + tcp[18:]
    ip = struct.pack(">BBHHHBBH", 0x45, 0, 20 + len(tcp), 0x3344, 0, 64, 6, 0) + src_ip + dst_ip
    ip = ip[:10] + struct.pack(">H", csum(ip)) + ip[12:]
    return add_vlan_tag(dst_mac + src_mac + b"\x08\x00" + ip + tcp, vid)


def build_udp_frame(dst_mac, src_mac, src_ip, dst_ip, sport, dport, payload, vid=0):
    ulen = 8 + len(payload)
    udp = struct.pack(">HHHH", sport, dport, ulen, 0) + payload
    pseudo = src_ip + dst_ip + bytes([0, 17]) + struct.pack(">H", ulen)
    ck = csum(pseudo + udp)
    if ck == 0:
        ck = 0xFFFF
    udp = udp[:6] + struct.pack(">H", ck) + udp[8:]
    ip = struct.pack(">BBHHHBBH", 0x45, 0, 20 + ulen, 0x5566, 0, 64, 17, 0) + src_ip + dst_ip
    ip = ip[:10] + struct.pack(">H", csum(ip)) + ip[12:]
    return add_vlan_tag(dst_mac + src_mac + b"\x08\x00" + ip + udp, vid)


def build_qinq_tcp(dst_mac, src_mac, src_ip, dst_ip, sport, dport, ether2=0x8100):
    inner = build_tcp_frame(dst_mac, src_mac, src_ip, dst_ip, sport, dport, 0x20001000, 0, 0x02)[12:]
    return dst_mac + src_mac + struct.pack(">HH", ether2, 20) + struct.pack(">HH", 0x8100, 30) + inner


def build_dhcpv4_client(chaddr, xid, msg_type, requested_ip=None, server_id=None, ciaddr=b"\x00\x00\x00\x00"):
    pkt = bytearray(240)
    pkt[0] = 1  # BOOTREQUEST
    pkt[1] = 1
    pkt[2] = 6
    pkt[4:8] = struct.pack(">I", xid)
    pkt[10:12] = struct.pack(">H", 0x8000)  # broadcast flag
    pkt[12:16] = ciaddr
    pkt[28:34] = chaddr
    pkt[236:240] = bytes([99, 130, 83, 99])
    opts = bytearray()
    opts += bytes([53, 1, msg_type])
    opts += bytes([61, 7, 1]) + chaddr
    if requested_ip is not None:
        opts += bytes([50, 4]) + requested_ip
    if server_id is not None:
        opts += bytes([54, 4]) + server_id
    opts += bytes([55, 4, 1, 3, 6, 15])
    opts += bytes([255])
    return bytes(pkt) + bytes(opts)


def build_dhcpv4_srv_reply(req_bootp, srv_mac, yiaddr, mask, gw, dns, srv_ip, lease_s, msg_type):
    xid = req_bootp[4:8]
    chaddr = req_bootp[28:34]
    resp = bytearray(240)
    resp[0] = 2
    resp[1] = 1
    resp[2] = 6
    resp[4:8] = xid
    resp[16:20] = yiaddr
    resp[28:34] = chaddr
    resp[236:240] = bytes([99, 130, 83, 99])
    opts = bytearray()
    opts += bytes([53, 1, msg_type])
    opts += bytes([54, 4]) + srv_ip
    opts += bytes([51, 4]) + struct.pack(">I", lease_s)
    opts += bytes([1, 4]) + mask
    opts += bytes([3, 4]) + gw
    opts += bytes([6, 4]) + dns
    opts += bytes([255])
    bootp = bytes(resp) + bytes(opts)
    udp_len = 8 + len(bootp)
    udp = struct.pack(">HHHH", 67, 68, udp_len, 0) + bootp
    ip_total = 20 + udp_len
    ip = struct.pack(">BBHHHBBH", 0x45, 0, ip_total, 0x7788, 0, 64, 17, 0) + srv_ip + bytes([255, 255, 255, 255])
    ip = ip[:10] + struct.pack(">H", csum(ip)) + ip[12:]
    return chaddr + srv_mac + b"\x08\x00" + ip + udp


def build_dhcpv6_eth_reply(msg_type, tx_id, client_mac, client_duid, srv_mac, prefix_bytes, prefix_len):
    srv_duid = struct.pack(">HH", 3, 1) + srv_mac
    iaprefix = struct.pack(">HHIIB", 26, 25, 300, 600, prefix_len) + prefix_bytes
    ia_pd = struct.pack(">HHIII", 25, 12 + len(iaprefix), 1, 150, 240) + iaprefix
    dns_v6 = bytes.fromhex("26064700470000000000000000001111")
    opts = bytearray()
    opts += struct.pack(">HH", 1, len(client_duid)) + client_duid
    opts += struct.pack(">HH", 2, len(srv_duid)) + srv_duid
    opts += ia_pd
    opts += struct.pack(">HH", 23, len(dns_v6)) + dns_v6
    dhcp = bytes([msg_type]) + tx_id + bytes(opts)
    udp_len = 8 + len(dhcp)
    src_ip = bytes.fromhex("fe800000000000005055aafffe000301")
    dst_ip = bytes([
        0xFE, 0x80, 0, 0, 0, 0, 0, 0,
        client_mac[0] ^ 0x02, client_mac[1], client_mac[2], 0xFF, 0xFE, client_mac[3], client_mac[4], client_mac[5]
    ])
    udp_hdr = bytearray(struct.pack(">HHHH", 547, 546, udp_len, 0))
    pseudo = src_ip + dst_ip + struct.pack(">II", udp_len, 17)
    ck = csum(pseudo + bytes(udp_hdr) + dhcp)
    if ck == 0:
        ck = 0xFFFF
    udp_hdr[6:8] = struct.pack(">H", ck)
    ip6 = struct.pack(">IHBB", 0x60000000, udp_len, 17, 64) + src_ip + dst_ip
    return client_mac + srv_mac + b"\x86\xdd" + ip6 + bytes(udp_hdr) + dhcp


def parse_dhcpv4_reply(fr):
    vid, ufr, is_qinq = strip_vlan_tag(fr)
    if is_qinq or len(ufr) < 14 + 20 + 8 + 240 or ufr[12:14] != b"\x08\x00" or ufr[23] != 17:
        return None
    ihl = (ufr[14] & 0x0F) * 4
    u = 14 + ihl
    sport, dport, ulen, _ = struct.unpack(">HHHH", ufr[u:u + 8])
    if sport != 67 or dport != 68 or u + ulen > len(ufr):
        return None
    b = ufr[u + 8:u + ulen]
    if len(b) < 241 or b[0] != 2 or b[236:240] != bytes([99, 130, 83, 99]):
        return None
    xid = struct.unpack(">I", b[4:8])[0]
    yiaddr = b[16:20]
    chaddr = b[28:34]
    opts = {}
    i = 240
    while i < len(b):
        c = b[i]
        if c == 0:
            i += 1
            continue
        if c == 255:
            break
        if i + 1 >= len(b):
            break
        ln = b[i + 1]
        if i + 2 + ln > len(b):
            break
        opts[c] = b[i + 2:i + 2 + ln]
        i += 2 + ln
    if 53 not in opts or len(opts[53]) < 1:
        return None
    return {
        "vid": vid,
        "xid": xid,
        "yiaddr": yiaddr,
        "chaddr": chaddr,
        "msg_type": opts[53][0],
        "server_id": opts.get(54),
        "mask": opts.get(1),
        "router": opts.get(3),
        "dns": opts.get(6),
    }


def parse_icmpv6_ra(fr):
    vid, ufr, is_qinq = strip_vlan_tag(fr)
    if is_qinq or len(ufr) < 14 + 40 + 16 or ufr[12:14] != b"\x86\xdd" or ufr[20] != 58:
        return None
    icmp = ufr[54:]
    if icmp[0] != 134 or icmp[1] != 0:
        return None
    prefix = None
    plen = 0
    pos = 16
    while pos + 2 <= len(icmp):
        otype = icmp[pos]
        ounits = icmp[pos + 1]
        if ounits == 0 or pos + ounits * 8 > len(icmp):
            break
        obytes = ounits * 8
        if otype == 3 and obytes == 32:
            plen = icmp[pos + 2]
            prefix = icmp[pos + 16:pos + 32]
        pos += obytes
    return {"vid": vid, "prefix": prefix, "plen": plen}


def parse_tcp_ip_eth(fr):
    vid, ufr, is_qinq = strip_vlan_tag(fr)
    if is_qinq or len(ufr) < 54 or ufr[12:14] != b"\x08\x00" or ufr[23] != 6:
        return None
    ihl = (ufr[14] & 0x0F) * 4
    total = struct.unpack(">H", ufr[16:18])[0]
    t = 14 + ihl
    if ihl < 20 or total < ihl + 20 or 14 + total > len(ufr):
        return None
    sport, dport, seq, ack, off_b, flags = struct.unpack(">HHIIBB", ufr[t:t + 14])
    hlen = (off_b >> 4) * 4
    if hlen < 20 or ihl + hlen > total:
        return None
    tcp_seg = ufr[t:14 + total]
    return {
        "vid": vid,
        "src_mac": ufr[6:12],
        "dst_mac": ufr[0:6],
        "src_ip": ufr[26:30],
        "dst_ip": ufr[30:34],
        "sport": sport,
        "dport": dport,
        "seq": seq,
        "ack": ack,
        "flags": flags,
        "payload": ufr[t + hlen:14 + total],
        "ip_ok": verify_ipv4_cksum(ufr[14:14 + ihl]),
        "tcp_ok": verify_tcp_cksum(ufr[26:30], ufr[30:34], tcp_seg),
    }


def parse_udp_ip_eth(fr):
    vid, ufr, is_qinq = strip_vlan_tag(fr)
    if is_qinq or len(ufr) < 42 or ufr[12:14] != b"\x08\x00" or ufr[23] != 17:
        return None
    ihl = (ufr[14] & 0x0F) * 4
    total = struct.unpack(">H", ufr[16:18])[0]
    u = 14 + ihl
    if ihl < 20 or total < ihl + 8 or 14 + total > len(ufr):
        return None
    sport, dport, ulen, _ = struct.unpack(">HHHH", ufr[u:u + 8])
    if ulen < 8 or u + ulen > 14 + total:
        return None
    return {
        "vid": vid,
        "src_ip": ufr[26:30],
        "dst_ip": ufr[30:34],
        "sport": sport,
        "dport": dport,
        "payload": ufr[u + 8:u + ulen],
        "ip_ok": verify_ipv4_cksum(ufr[14:14 + ihl]),
    }


def build_icmp_reply_from_req(fr, dst_mac, src_mac):
    if len(fr) < 42 or fr[12:14] != b"\x08\x00" or fr[23] != 1:
        return None
    ihl = (fr[14] & 0x0F) * 4
    total = struct.unpack(">H", fr[16:18])[0]
    if 14 + total > len(fr) or ihl < 20:
        return None
    ic = bytearray(fr[14 + ihl:14 + total])
    if len(ic) < 8 or ic[0] != 8:
        return None
    ic[0] = 0
    ic[2:4] = b"\x00\x00"
    ck = csum(ic)
    ic[2:4] = struct.pack(">H", ck)
    ip = bytearray(fr[14:14 + ihl])
    ip[12:16], ip[16:20] = fr[30:34], fr[26:30]
    ip[10:12] = b"\x00\x00"
    ip[10:12] = struct.pack(">H", csum(ip))
    return dst_mac + src_mac + b"\x08\x00" + bytes(ip) + bytes(ic)


def build_dns_a_query(txid, name):
    labels = b"".join(bytes([len(p)]) + p.encode() for p in name.split(".")) + b"\x00"
    return struct.pack(">HHHHHH", txid, 0x0100, 1, 0, 0, 0) + labels + struct.pack(">HH", 1, 1)


def parse_dns_a_answer(pay, expect_txid):
    if len(pay) < 12:
        return None
    txid, flags, qd, an, _, _ = struct.unpack(">HHHHHH", pay[:12])
    if txid != expect_txid or (flags & 0x8000) == 0 or (flags & 0x000F) != 0 or an < 1:
        return None
    pos = 12
    for _ in range(qd):
        while pos < len(pay):
            ln = pay[pos]
            if ln == 0:
                pos += 1
                break
            if (ln & 0xC0) == 0xC0:
                pos += 2
                break
            pos += 1 + ln
        pos += 4
    while pos + 12 <= len(pay):
        if (pay[pos] & 0xC0) == 0xC0:
            pos += 2
        else:
            while pos < len(pay) and pay[pos] != 0:
                pos += 1 + pay[pos]
            pos += 1
        rtype, rclass, _ttl, rdlen = struct.unpack(">HHIH", pay[pos:pos + 10])
        pos += 10
        if rtype == 1 and rclass == 1 and rdlen == 4 and pos + 4 <= len(pay):
            return pay[pos:pos + 4]
        pos += rdlen
    return None


def run_selftest():
    disc = build_dhcpv4_client(LAN_STA_MAC, 0x12345678, 1)
    assert len(disc) >= 250 and disc[236:240] == bytes([99, 130, 83, 99])
    fr = build_dhcpv4_srv_reply(disc, WAN_SRV_MAC, bytes([192, 168, 60, 100]), bytes([255, 255, 255, 0]), GUEST_GW_IP, GUEST_GW_IP, GUEST_GW_IP, 3600, 2)
    tagged = add_vlan_tag(fr, 20)
    parsed = parse_dhcpv4_reply(tagged)
    assert parsed and parsed["vid"] == 20 and parsed["yiaddr"] == bytes([192, 168, 60, 100]) and parsed["msg_type"] == 2

    qinq = build_qinq_tcp(LAN_GUEST_MAC, GUEST_STA_MAC, GUEST_GW_IP, WAN_PEER_IP, 40000, 443, 0x8100)
    assert strip_vlan_tag(qinq)[2] is True
    svlan = build_qinq_tcp(LAN_GUEST_MAC, GUEST_STA_MAC, GUEST_GW_IP, WAN_PEER_IP, 40000, 443, 0x88A8)
    assert strip_vlan_tag(svlan)[2] is True

    # Build a synthetic RA for VLAN 20 and verify parser.
    hdr = struct.pack(">BBHBBHII", 134, 0, 0, 64, 0, 1800, 0, 0)
    pfx20 = bytes.fromhex("20010db8420000140000000000000000")
    pio = struct.pack(">BBBBIII16s", 3, 4, 64, 0xC0, 86400, 14400, 0, pfx20)
    ra_eth = add_vlan_tag(
        bytes.fromhex("333300000001") + LAN_GUEST_MAC + b"\x86\xdd"
        + struct.pack(">IHBB", 0x60000000, len(hdr) + len(pio), 58, 255)
        + bytes.fromhex("fe800000000000000000000000000001")
        + bytes.fromhex("ff020000000000000000000000000001")
        + hdr + pio,
        20,
    )
    pr = parse_icmpv6_ra(ra_eth)
    assert pr and pr["vid"] == 20 and pr["plen"] == 64 and pr["prefix"] == pfx20

    pd = build_dhcpv6_eth_reply(7, b"\x01\x02\x03", WAN_GUEST_MAC, b"\x00\x03\x00\x01" + WAN_GUEST_MAC, WAN_SRV_MAC, PD_PREFIX, 56)
    assert len(pd) > 90
    spoof_arp = build_arp(2, GUEST_SPOOF_MAC, bytes([192, 168, 50, 100]), LAN_GUEST_MAC, LAN_GW_IP, LAN_GUEST_MAC, vid=20)
    assert strip_vlan_tag(spoof_arp)[0] == 20
    print("afrispot-peer selftest PASS")


def accept_one(srv, name):
    conn, _ = srv.accept()
    srv.close()
    return Wire(conn, name)


def run_live(port_file, phase_dir, done_file, fail_file):
    def fail(msg):
        say(f"FAIL: {msg}")
        with open(fail_file, "w") as f:
            f.write(msg + "\n")
        raise SystemExit(1)

    def marker(name):
        with open(os.path.join(phase_dir, name), "w") as f:
            f.write("ok\n")

    def bind_srv():
        s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        s.bind(("127.0.0.1", 0))
        s.listen(1)
        return s, s.getsockname()[1]

    s0, p0 = bind_srv()
    s1, p1 = bind_srv()
    with open(port_file, "w") as f:
        f.write(f"{p0} {p1}\n")
    say(f"listening wan={p0} lan={p1}")

    w0 = accept_one(s0, "wan0")
    w1 = accept_one(s1, "lan1")
    say("both QEMU NIC sockets connected")

    wan_v4_ok = False
    wan_v6_ok = False
    wan_tcp_conns = {}
    wan_seen_ports = []  # list of (sport, dport, src_ip, dst_ip) seen on WAN
    wan_block_watch_ports = set()

    ra_seen = {}  # vid (0, 20, 30) -> prefix bytes

    # State machine per phase:
    # Phase "dhcp": DHCPv4 DISCOVER->OFFER->REQUEST->ACK for LAN (0), GUEST (20), IOT (30) + wait 3 SLAAC RAs
    leases = {}
    dhcp_state = {
        0: {"mac": LAN_STA_MAC, "xid": 0x10100001, "step": "INIT", "last": 0.0, "ip": None},
        20: {"mac": GUEST_STA_MAC, "xid": 0x10100020, "step": "INIT", "last": 0.0, "ip": None},
        30: {"mac": IOT_STA_MAC, "xid": 0x10100030, "step": "INIT", "last": 0.0, "ip": None},
    }
    dhcp_active = False
    dhcp_done = False

    # Active LAN test sub-step
    cur_phase = None
    phase_sub = {}

    def lan_send_tcp_client(st_key, mac, src_ip, dst_ip, sport, dport, vid, pay, seq=0x30001000):
        syn = build_tcp_frame(LAN_GUEST_MAC, mac, src_ip, dst_ip, sport, dport, seq, 0, 0x02, vid=vid)
        w1.send_frame(syn)
        return {
            "key": st_key,
            "mac": mac,
            "src_ip": src_ip,
            "dst_ip": dst_ip,
            "sport": sport,
            "dport": dport,
            "vid": vid,
            "pay": pay,
            "seq": seq,
            "ack": 0,
            "state": "SYN_SENT",
            "tx_at": time.time(),
            "reply": None,
            "reply_src_ip": None,
            "reply_vid": None,
        }

    t_end = time.time() + 180
    while time.time() < t_end:
        if os.path.exists(done_file):
            break

        # ---- Drive Phase Transitions ----
        if not dhcp_done and os.path.exists(os.path.join(phase_dir, "dhcp.go")):
            dhcp_active = True
            now = time.time()
            for vid, st in dhcp_state.items():
                if st["step"] == "INIT" and now - st["last"] > 0.6:
                    pay = build_dhcpv4_client(st["mac"], st["xid"], 1)
                    fr = build_udp_frame(b"\xff\xff\xff\xff\xff\xff", st["mac"], bytes(4), bytes([255, 255, 255, 255]), 68, 67, pay, vid=vid)
                    w1.send_frame(fr)
                    st["last"] = now
                elif st["step"] == "OFFERED" and now - st["last"] > 0.6:
                    pay = build_dhcpv4_client(st["mac"], st["xid"], 3, requested_ip=st["offer_ip"], server_id=st["srv_id"])
                    fr = build_udp_frame(b"\xff\xff\xff\xff\xff\xff", st["mac"], bytes(4), bytes([255, 255, 255, 255]), 68, 67, pay, vid=vid)
                    w1.send_frame(fr)
                    st["last"] = now

            if all(st["step"] == "BOUND" for st in dhcp_state.values()) and 0 in ra_seen and 20 in ra_seen and 30 in ra_seen:
                # Emit gratuitous ARP for all 3 clients so router LAN_ARP_CACHE learns them for return NAT traffic
                for vid, st in dhcp_state.items():
                    w1.send_frame(build_arp(1, st["mac"], st["ip"], b"\x00" * 6, {0: LAN_GW_IP, 20: GUEST_GW_IP, 30: IOT_GW_IP}[vid], LAN_GUEST_MAC, vid=vid))
                dhcp_done = True
                dhcp_active = False
                marker("dhcp.done")
                say("DHCPv4 + SLAAC /64 RA verified across LAN(0), Guest(20), and IoT(30)")

        if cur_phase is None and os.path.exists(os.path.join(phase_dir, "local_srv.go")) and not os.path.exists(os.path.join(phase_dir, "local_srv.done")):
            cur_phase = "local_srv"
            phase_sub = {
                "wan_snat": lan_send_tcp_client("wan_snat", LAN_STA_MAC, leases[0], WAN_PEER_IP, 40100, 8080, 0, b"LAN-TO-WAN"),
                "lan_http": lan_send_tcp_client("lan_http", LAN_STA_MAC, leases[0], LAN_GW_IP, 40101, 80, 0, b"GET / HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n"),
                "dns_txid": 0xAF53,
                "dns_done": False,
                "dns_last": 0.0,
            }

        if cur_phase is None and os.path.exists(os.path.join(phase_dir, "guest_vlan.go")) and not os.path.exists(os.path.join(phase_dir, "guest_vlan.done")):
            cur_phase = "guest_vlan"
            phase_sub = {
                "guest_wan": lan_send_tcp_client("guest_wan", GUEST_STA_MAC, leases[20], WAN_PEER_IP, 40200, 443, 20, b"GUEST-WAN-OK"),
                "post_spoof_lan": None,
                "probe_start": time.time(),
                "probe_last": 0.0,
                "qinq_sent": False,
                "forbidden_reply": False,
            }
            wan_block_watch_ports = {4444}

        if cur_phase is None and os.path.exists(os.path.join(phase_dir, "iot_offline.go")) and not os.path.exists(os.path.join(phase_dir, "iot_offline.done")):
            cur_phase = "iot_offline"
            wan_seen_ports.clear()
            wan_block_watch_ports = {443, 80}
            phase_sub = {
                "probe_start": time.time(),
                "probe_last": 0.0,
                "forbidden_reply": False,
            }

        if cur_phase is None and os.path.exists(os.path.join(phase_dir, "iot_allow.go")) and not os.path.exists(os.path.join(phase_dir, "iot_allow.done")):
            cur_phase = "iot_allow"
            wan_seen_ports.clear()
            wan_block_watch_ports = {8080, 80}
            phase_sub = {
                "iot_wan": lan_send_tcp_client("iot_wan", IOT_STA_MAC, leases[30], WAN_PEER_IP, 40300, 443, 30, b"IOT-ALLOW-OK"),
                "probe_start": time.time(),
                "probe_last": 0.0,
                "forbidden_reply": False,
            }

        # Active phase retransmissions and probes
        now = time.time()
        if cur_phase == "local_srv":
            for k in ("wan_snat", "lan_http"):
                c = phase_sub[k]
                if c["state"] in ("SYN_SENT", "DATA_SENT") and now - c["tx_at"] > 0.7:
                    if c["state"] == "SYN_SENT":
                        w1.send_frame(build_tcp_frame(LAN_GUEST_MAC, c["mac"], c["src_ip"], c["dst_ip"], c["sport"], c["dport"], c["seq"], 0, 0x02, vid=c["vid"]))
                    else:
                        w1.send_frame(build_tcp_frame(LAN_GUEST_MAC, c["mac"], c["src_ip"], c["dst_ip"], c["sport"], c["dport"], c["seq"] + 1, c["ack"], 0x18, c["pay"], vid=c["vid"]))
                    c["tx_at"] = now
            if not phase_sub["dns_done"] and now - phase_sub["dns_last"] > 0.7:
                q = build_dns_a_query(phase_sub["dns_txid"], "www.afrisovera.local")
                w1.send_frame(build_udp_frame(LAN_GUEST_MAC, LAN_STA_MAC, leases[0], LAN_GW_IP, 51053, 53, q, vid=0))
                phase_sub["dns_last"] = now
            if phase_sub["wan_snat"]["reply"] == b"ECHO-WAN:LAN-TO-WAN" and phase_sub["lan_http"]["reply"] is not None and phase_sub["dns_done"]:
                if phase_sub["lan_http"]["reply_src_ip"] != LAN_GW_IP or not phase_sub["lan_http"]["reply"].startswith(b"HTTP/1.1 200 OK"):
                    fail(f"LAN HTTP failed or wrong src_ip: {phase_sub['lan_http']}")
                say("LAN SNAT + LAN HTTP :80 (local_ip=192.168.50.1) + LAN DNS :53 verified OK")
                marker("local_srv.done")
                cur_phase = None

        elif cur_phase == "guest_vlan":
            c = phase_sub["guest_wan"]
            if c["state"] in ("SYN_SENT", "DATA_SENT") and now - c["tx_at"] > 0.7:
                if c["state"] == "SYN_SENT":
                    w1.send_frame(build_tcp_frame(LAN_GUEST_MAC, c["mac"], c["src_ip"], c["dst_ip"], c["sport"], c["dport"], c["seq"], 0, 0x02, vid=20))
                else:
                    w1.send_frame(build_tcp_frame(LAN_GUEST_MAC, c["mac"], c["src_ip"], c["dst_ip"], c["sport"], c["dport"], c["seq"] + 1, c["ack"], 0x18, c["pay"], vid=20))
                c["tx_at"] = now
            if now - phase_sub["probe_last"] > 0.25 and now - phase_sub["probe_start"] < 0.8:
                for p_i, dst in enumerate((leases[0], leases[30], LAN_GW_IP, GUEST_GW_IP, WAN_IP)):
                    w1.send_frame(build_tcp_frame(LAN_GUEST_MAC, GUEST_STA_MAC, leases[20], dst, 42000 + p_i, 80, 0x40000000 + p_i, 0, 0x02, vid=20))
                # Inject spoofed 192.168.50.100 ARP and IPv4 from VLAN 20 to test BCP 38 & LAN_ARP_CACHE anti-poisoning.
                w1.send_frame(build_arp(1, GUEST_SPOOF_MAC, leases[0], b"\x00" * 6, LAN_GW_IP, LAN_GUEST_MAC, vid=20))
                w1.send_frame(build_arp(2, GUEST_SPOOF_MAC, leases[0], LAN_GUEST_MAC, LAN_GW_IP, LAN_GUEST_MAC, vid=20))
                w1.send_frame(build_tcp_frame(LAN_GUEST_MAC, GUEST_SPOOF_MAC, leases[0], WAN_PEER_IP, 42200, 4444, 0x40000100, 0, 0x02, vid=20))
                w1.send_frame(build_tcp_frame(LAN_GUEST_MAC, GUEST_SPOOF_MAC, leases[0], LAN_GW_IP, 42201, 80, 0x40000101, 0, 0x02, vid=20))
                w1.send_frame(build_qinq_tcp(LAN_GUEST_MAC, GUEST_STA_MAC, leases[20], WAN_PEER_IP, 42100, 4444, 0x8100))
                w1.send_frame(build_qinq_tcp(LAN_GUEST_MAC, GUEST_STA_MAC, leases[20], WAN_PEER_IP, 42101, 4444, 0x88A8))
                phase_sub["probe_last"] = now
            if phase_sub["post_spoof_lan"] is None and now - phase_sub["probe_start"] >= 0.85:
                phase_sub["post_spoof_lan"] = lan_send_tcp_client("post_spoof_lan", LAN_STA_MAC, leases[0], WAN_PEER_IP, 40201, 8080, 0, b"LAN-NOT-POISONED")
            pl = phase_sub["post_spoof_lan"]
            if pl is not None and pl["state"] in ("SYN_SENT", "DATA_SENT") and now - pl["tx_at"] > 0.7:
                if pl["state"] == "SYN_SENT":
                    w1.send_frame(build_tcp_frame(LAN_GUEST_MAC, pl["mac"], pl["src_ip"], pl["dst_ip"], pl["sport"], pl["dport"], pl["seq"], 0, 0x02, vid=0))
                else:
                    w1.send_frame(build_tcp_frame(LAN_GUEST_MAC, pl["mac"], pl["src_ip"], pl["dst_ip"], pl["sport"], pl["dport"], pl["seq"] + 1, pl["ack"], 0x18, pl["pay"], vid=0))
                pl["tx_at"] = now
            if c["reply"] == b"ECHO-WAN:GUEST-WAN-OK" and pl is not None and pl["reply"] == b"ECHO-WAN:LAN-NOT-POISONED" and now - phase_sub["probe_start"] >= 1.5:
                if c["reply_vid"] != 20:
                    fail(f"Guest WAN reply had vid={c['reply_vid']}, expected 20")
                if pl["reply_vid"] != 0 or pl.get("reply_dst_mac") != LAN_STA_MAC:
                    fail(f"LAN_ARP_CACHE poisoned by VLAN 20 spoof: vid={pl['reply_vid']} dst_mac={pl.get('reply_dst_mac')}")
                if phase_sub["forbidden_reply"]:
                    fail("Guest VLAN 20 reached a forbidden LAN/IoT/admin destination")
                say("Guest VLAN 20 WAN-only NAT + LAN/IoT/admin isolation + QinQ drop verified OK")
                say("Guest VLAN 20 BCP38 + LAN_ARP_CACHE anti-poisoning verified OK")
                wan_block_watch_ports.clear()
                marker("guest_vlan.done")
                cur_phase = None

        elif cur_phase == "iot_offline":
            if now - phase_sub["probe_last"] > 0.25 and now - phase_sub["probe_start"] < 1.2:
                for p_i, (dst, dport) in enumerate(((WAN_PEER_IP, 443), (leases[0], 80), (leases[20], 80), (IOT_GW_IP, 80))):
                    w1.send_frame(build_tcp_frame(LAN_GUEST_MAC, IOT_STA_MAC, leases[30], dst, 43000 + p_i, dport, 0x50000000 + p_i, 0, 0x02, vid=30))
                phase_sub["probe_last"] = now
            if now - phase_sub["probe_start"] >= 1.5:
                if phase_sub["forbidden_reply"]:
                    fail("IoT VLAN 30 received forbidden reply while Offline")
                say("IoT VLAN 30 default Offline isolation verified OK")
                wan_block_watch_ports.clear()
                marker("iot_offline.done")
                cur_phase = None

        elif cur_phase == "iot_allow":
            c = phase_sub["iot_wan"]
            if c["state"] in ("SYN_SENT", "DATA_SENT") and now - c["tx_at"] > 0.7:
                if c["state"] == "SYN_SENT":
                    w1.send_frame(build_tcp_frame(LAN_GUEST_MAC, c["mac"], c["src_ip"], c["dst_ip"], c["sport"], c["dport"], c["seq"], 0, 0x02, vid=30))
                else:
                    w1.send_frame(build_tcp_frame(LAN_GUEST_MAC, c["mac"], c["src_ip"], c["dst_ip"], c["sport"], c["dport"], c["seq"] + 1, c["ack"], 0x18, c["pay"], vid=30))
                c["tx_at"] = now
            if now - phase_sub["probe_last"] > 0.25 and now - phase_sub["probe_start"] < 1.2:
                for p_i, (dst, dport) in enumerate(((WAN_PEER_IP, 8080), (leases[0], 80), (leases[20], 80))):
                    w1.send_frame(build_tcp_frame(LAN_GUEST_MAC, IOT_STA_MAC, leases[30], dst, 44000 + p_i, dport, 0x60000000 + p_i, 0, 0x02, vid=30))
                phase_sub["probe_last"] = now
            if c["reply"] == b"ECHO-WAN:IOT-ALLOW-OK" and now - phase_sub["probe_start"] >= 1.5:
                if c["reply_vid"] != 30:
                    fail(f"IoT allowlist WAN reply had vid={c['reply_vid']}, expected 30")
                if phase_sub["forbidden_reply"]:
                    fail("IoT VLAN 30 reached non-allowlisted WAN or LAN/Guest host")
                say("IoT VLAN 30 allowlist pass + LAN/Guest/non-allowlist isolation verified OK")
                wan_block_watch_ports.clear()
                marker("iot_allow.done")
                cur_phase = None

        rlist, _, _ = select.select([w0.s, w1.s], [], [], 0.05)

        # ---- WIRE 0: WAN ----
        if w0.s in rlist:
            for fr in w0.drain_frames():
                if len(fr) >= 14 and fr[12:14] in (b"\x81\x00", b"\x88\xa8"):
                    fail("802.1Q VLAN tag leaked onto WAN interface eth0")
                if len(fr) >= 42 and fr[12:14] == b"\x08\x06" and struct.unpack(">H", fr[20:22])[0] == 1:
                    tpa = fr[38:42]
                    if tpa in (WAN_GW, WAN_PEER_IP, REPORT_IP):
                        w0.send_frame(build_arp(2, WAN_SRV_MAC, tpa, fr[22:28], fr[28:32], fr[6:12]))
                        continue
                # DHCPv4 (UDP 68 -> 67)
                if len(fr) >= 14 + 20 + 8 + 240 and fr[12:14] == b"\x08\x00" and fr[23] == 17:
                    ihl = (fr[14] & 0x0F) * 4
                    u = 14 + ihl
                    sport, dport = struct.unpack(">HH", fr[u:u + 4])
                    if sport == 68 and dport == 67:
                        bootp = fr[u + 8:]
                        mtype = 0
                        i = 240
                        while i < len(bootp) and bootp[i] != 255:
                            if bootp[i] == 0:
                                i += 1
                                continue
                            if i + 1 >= len(bootp):
                                break
                            ln = bootp[i + 1]
                            if bootp[i] == 53 and ln >= 1:
                                mtype = bootp[i + 2]
                            i += 2 + ln
                        if mtype == 1:
                            w0.send_frame(build_dhcpv4_srv_reply(bootp, WAN_SRV_MAC, WAN_IP, WAN_MASK, WAN_GW, WAN_DNS, WAN_GW, 300, 2))
                        elif mtype == 3:
                            w0.send_frame(build_dhcpv4_srv_reply(bootp, WAN_SRV_MAC, WAN_IP, WAN_MASK, WAN_GW, WAN_DNS, WAN_GW, 300, 5))
                            wan_v4_ok = True
                            if wan_v4_ok and wan_v6_ok:
                                marker("wan_ready.ok")
                        continue
                # DHCPv6 IA_PD (UDP 546 -> 547)
                if len(fr) >= 14 + 40 + 8 + 16 and fr[12:14] == b"\x86\xdd" and fr[20] == 17:
                    sport, dport = struct.unpack(">HH", fr[54:58])
                    if sport == 546 and dport == 547:
                        dhcp = fr[62:]
                        mtype = dhcp[0]
                        tx_id = dhcp[1:4]
                        client_duid = b"\x00\x03\x00\x01" + fr[6:12]
                        if mtype == 1:
                            w0.send_frame(build_dhcpv6_eth_reply(2, tx_id, fr[6:12], client_duid, WAN_SRV_MAC, PD_PREFIX, 56))
                        elif mtype == 3:
                            w0.send_frame(build_dhcpv6_eth_reply(7, tx_id, fr[6:12], client_duid, WAN_SRV_MAC, PD_PREFIX, 56))
                            wan_v6_ok = True
                            if wan_v4_ok and wan_v6_ok:
                                marker("wan_ready.ok")
                        continue
                # ICMP Echo Request on WAN
                if len(fr) >= 42 and fr[12:14] == b"\x08\x00" and fr[23] == 1:
                    rep = build_icmp_reply_from_req(fr, fr[6:12], WAN_SRV_MAC)
                    if rep:
                        w0.send_frame(rep)
                    continue
                # IPv4 TCP on WAN
                tp = parse_tcp_ip_eth(fr)
                if tp:
                    if tp["src_ip"][0:3] in (b"\xc0\xa8\x32", b"\xc0\xa8\x3c", b"\xc0\xa8\x46"):
                        fail(f"un-NATed RFC1918 source IP leaked onto WAN: {list(tp['src_ip'])}")
                    if tp["dst_ip"] == REPORT_IP and tp["dport"] == 7700:
                        k = ("rep", tp["sport"])
                        st = wan_tcp_conns.setdefault(k, {"srv_seq": 0x77000001, "data": bytearray()})
                        if tp["flags"] & 0x02:
                            w0.send_frame(build_tcp_frame(tp["src_mac"], WAN_SRV_MAC, REPORT_IP, tp["src_ip"], 7700, tp["sport"], st["srv_seq"], (tp["seq"] + 1) & 0xFFFFFFFF, 0x12))
                        else:
                            if tp["payload"]:
                                st["data"].extend(tp["payload"])
                            ack_n = (tp["seq"] + len(tp["payload"]) + (1 if tp["flags"] & 0x01 else 0)) & 0xFFFFFFFF
                            w0.send_frame(build_tcp_frame(tp["src_mac"], WAN_SRV_MAC, REPORT_IP, tp["src_ip"], 7700, tp["sport"], st["srv_seq"] + 1, ack_n, 0x11 if (tp["flags"] & 0x01) else 0x10))
                            if tp["flags"] & 0x01:
                                with open(os.path.join(phase_dir, "report.txt"), "wb") as rf:
                                    rf.write(bytes(st["data"]))
                                marker("report.done")
                        continue
                    if tp["dst_ip"] == WAN_PEER_IP:
                        if tp["dport"] in wan_block_watch_ports:
                            fail(f"blocked VLAN/QinQ packet escaped onto WAN dport={tp['dport']}")
                        k = ("wan", tp["dport"], tp["sport"])
                        if tp["flags"] & 0x02:
                            st = wan_tcp_conns.setdefault(k, {"srv_seq": 0x80001000})
                            w0.send_frame(build_tcp_frame(tp["src_mac"], WAN_SRV_MAC, tp["dst_ip"], tp["src_ip"], tp["dport"], tp["sport"], st["srv_seq"], (tp["seq"] + 1) & 0xFFFFFFFF, 0x12))
                        elif tp["payload"]:
                            st = wan_tcp_conns.get(k, {"srv_seq": 0x80001000})
                            w0.send_frame(build_tcp_frame(tp["src_mac"], WAN_SRV_MAC, tp["dst_ip"], tp["src_ip"], tp["dport"], tp["sport"], st["srv_seq"] + 1, (tp["seq"] + len(tp["payload"])) & 0xFFFFFFFF, 0x18, b"ECHO-WAN:" + tp["payload"]))
                        elif tp["flags"] & 0x01:
                            st = wan_tcp_conns.get(k, {"srv_seq": 0x80001000})
                            w0.send_frame(build_tcp_frame(tp["src_mac"], WAN_SRV_MAC, tp["dst_ip"], tp["src_ip"], tp["dport"], tp["sport"], st["srv_seq"] + 40, (tp["seq"] + 1) & 0xFFFFFFFF, 0x11))

        # ---- WIRE 1: LAN/VLAN Trunk ----
        if w1.s in rlist:
            for fr in w1.drain_frames():
                if len(fr) >= 6 and fr[0:6] == GUEST_SPOOF_MAC:
                    fail("VLAN 20 spoofed MAC received router traffic (LAN_ARP_CACHE poisoned)")
                # 1. Record ICMPv6 Router Advertisements continuously
                ra = parse_icmpv6_ra(fr)
                if ra and ra["prefix"] is not None:
                    expect_sub = {0: 0x00, 20: 0x14, 30: 0x1E}.get(ra["vid"])
                    if expect_sub is not None and ra["plen"] == 64 and ra["prefix"][:7] == PD_PREFIX[:7] and ra["prefix"][7] == expect_sub:
                        if ra["vid"] not in ra_seen:
                            ra_seen[ra["vid"]] = ra["prefix"]
                            say(f"observed SLAAC /64 RA on vlan={ra['vid']} (subnet_id=0x{expect_sub:02x})")
                    continue

                # 2. ARP replies for our virtual LAN/Guest/IoT stations
                vid_a, ufr_a, qinq_a = strip_vlan_tag(fr)
                if not qinq_a and len(ufr_a) >= 42 and ufr_a[12:14] == b"\x08\x06" and struct.unpack(">H", ufr_a[20:22])[0] == 1:
                    tpa = ufr_a[38:42]
                    for vid_k, st_mac in ((0, LAN_STA_MAC), (20, GUEST_STA_MAC), (30, IOT_STA_MAC)):
                        if vid_k in leases and tpa == leases[vid_k]:
                            w1.send_frame(build_arp(2, st_mac, tpa, ufr_a[22:28], ufr_a[28:32], ufr_a[6:12], vid=vid_k))
                            break
                    continue

                # 3. DHCPv4 OFFER/ACK from ring-3 afri-dhcpd
                dr = parse_dhcpv4_reply(fr)
                if dr:
                    st = dhcp_state.get(dr["vid"])
                    if st and dr["xid"] == st["xid"] and dr["chaddr"] == st["mac"]:
                        if dr["msg_type"] == 2 and st["step"] == "INIT":
                            st["offer_ip"] = dr["yiaddr"]
                            st["srv_id"] = dr["server_id"]
                            st["step"] = "OFFERED"
                            st["last"] = 0.0
                        elif dr["msg_type"] == 5 and st["step"] == "OFFERED":
                            exp_pre = {0: bytes([192, 168, 50]), 20: bytes([192, 168, 60]), 30: bytes([192, 168, 70])}[dr["vid"]]
                            if dr["yiaddr"][:3] != exp_pre or not (100 <= dr["yiaddr"][3] <= 199):
                                fail(f"DHCPACK vlan={dr['vid']} bad IP {list(dr['yiaddr'])}")
                            st["ip"] = dr["yiaddr"]
                            leases[dr["vid"]] = dr["yiaddr"]
                            st["step"] = "BOUND"
                            say(f"DHCPv4 bound vlan={dr['vid']} ip={dr['yiaddr'][0]}.{dr['yiaddr'][1]}.{dr['yiaddr'][2]}.{dr['yiaddr'][3]}")
                    continue

                # 4. LAN DNS UDP/53 reply
                up = parse_udp_ip_eth(fr)
                if up and cur_phase == "local_srv" and up["dport"] == 51053 and up["sport"] == 53:
                    ans = parse_dns_a_answer(up["payload"], phase_sub["dns_txid"])
                    if ans is not None and up["src_ip"] == LAN_GW_IP:
                        phase_sub["dns_done"] = True
                    continue

                # 5. LAN/Guest/IoT TCP replies
                tp = parse_tcp_ip_eth(fr)
                if tp and tp["dst_mac"] == GUEST_SPOOF_MAC:
                    fail("VLAN 20 spoofed MAC received router traffic (LAN_ARP_CACHE poisoned)")
                if tp and cur_phase in ("local_srv", "guest_vlan", "iot_offline", "iot_allow"):
                    if not (tp["ip_ok"] and tp["tcp_ok"]):
                        fail(f"LAN rx bad csum ip={tp['ip_ok']} tcp={tp['tcp_ok']}")
                    # Check forbidden probe replies first
                    if cur_phase in ("guest_vlan", "iot_offline", "iot_allow"):
                        base = {"guest_vlan": 42000, "iot_offline": 43000, "iot_allow": 44000}[cur_phase]
                        if (base <= tp["dport"] < base + 10 or (cur_phase == "guest_vlan" and 42200 <= tp["dport"] < 42210)) and (tp["flags"] & 0x12):
                            phase_sub["forbidden_reply"] = True
                            continue
                    # Match active TCP clients
                    clients = []
                    if cur_phase == "local_srv":
                        clients = [phase_sub["wan_snat"], phase_sub["lan_http"]]
                    elif cur_phase == "guest_vlan":
                        clients = [phase_sub["guest_wan"]]
                        if phase_sub["post_spoof_lan"] is not None:
                            clients.append(phase_sub["post_spoof_lan"])
                    elif cur_phase == "iot_allow":
                        clients = [phase_sub["iot_wan"]]
                    for c in clients:
                        if tp["dport"] == c["sport"]:
                            if c["state"] == "SYN_SENT" and (tp["flags"] & 0x12) == 0x12:
                                c["ack"] = (tp["seq"] + 1) & 0xFFFFFFFF
                                c["state"] = "DATA_SENT"
                                c["tx_at"] = time.time()
                                w1.send_frame(build_tcp_frame(LAN_GUEST_MAC, c["mac"], c["src_ip"], c["dst_ip"], c["sport"], c["dport"], c["seq"] + 1, c["ack"], 0x10, vid=c["vid"]))
                                w1.send_frame(build_tcp_frame(LAN_GUEST_MAC, c["mac"], c["src_ip"], c["dst_ip"], c["sport"], c["dport"], c["seq"] + 1, c["ack"], 0x18, c["pay"], vid=c["vid"]))
                            elif c["state"] == "DATA_SENT" and tp["payload"]:
                                c["reply"] = tp["payload"]
                                c["reply_src_ip"] = tp["src_ip"]
                                c["reply_vid"] = tp["vid"]
                                c["reply_dst_mac"] = tp["dst_mac"]
                                c["state"] = "DONE"
                                ack_n = (tp["seq"] + len(tp["payload"])) & 0xFFFFFFFF
                                w1.send_frame(build_tcp_frame(LAN_GUEST_MAC, c["mac"], c["src_ip"], c["dst_ip"], c["sport"], c["dport"], c["seq"] + 1 + len(c["pay"]), ack_n, 0x11, vid=c["vid"]))

    say("afrispot-peer finished cleanly")


if __name__ == "__main__":
    if len(sys.argv) == 2 and sys.argv[1] == "--selftest":
        run_selftest()
        sys.exit(0)
    if len(sys.argv) != 5:
        print("usage: afrispot-peer.py --selftest | <portfile> <phase_dir> <done_file> <fail_file>", file=sys.stderr)
        sys.exit(2)
    run_live(sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4])
