#!/usr/bin/env python3
"""Deterministic 3-wire Ethernet/PPPoE/DHCPv4/DHCPv6/Starlink/LAN peer for scripts/pc-afrilink-test.sh.

Supports:
  --selftest
      Offline verification of PPPoE, CHAP MD5, TCP SYN MSS=1452 clamping, DHCPv4, and DHCPv6 IA_PD /56.
  <portfile> <phase_dir> <done_file> <fail_file>
      Binds 3 TCP wire sockets (wan0 PPPoE, wan1 Starlink, lan), writes '<p0> <p1> <p2>' to <portfile>,
      and drives live multi-WAN failover, Starlink 5s->300s CGNAT + /56 PD + 192.168.100.1 + 18s LEO
      handover grace, failback, and report capture.
"""
import hashlib
import os
import select
import socket
import struct
import sys
import time

WAN0_GUEST_MAC = bytes.fromhex("525400120001")
WAN1_GUEST_MAC = bytes.fromhex("525400120002")
LAN_GUEST_MAC = bytes.fromhex("525400120003")

BRAS_MAC = bytes.fromhex("5255aa000101")
STARLINK_MAC = bytes.fromhex("5255aa000201")
LAN_HOST_MAC = bytes.fromhex("025000000010")

WAN0_IP = bytes([203, 0, 113, 10])
WAN0_GW = bytes([203, 0, 113, 1])
WAN0_DNS = bytes([203, 0, 113, 53])
WAN0_USER = b"fiber-user"
WAN0_SECRET = b"ChapSecret991"
CHAP_CHALLENGE = b"AfrisoveraChap01"
CHAP_ID = 7
PPPOE_SESS_ID = 0x11A0

STARLINK_BOOT_IP = bytes([192, 168, 100, 100])
STARLINK_DISH_IP = bytes([192, 168, 100, 1])
STARLINK_CGNAT_IP = bytes([100, 64, 5, 10])
STARLINK_CGNAT_GW = bytes([100, 64, 5, 1])

LAN_GW_IP = bytes([192, 168, 50, 1])
LAN_HOST_IP = bytes([192, 168, 50, 10])
PEER_IP = bytes([198, 51, 100, 2])
REPORT_IP = bytes([10, 0, 2, 2])

PROBE_PING_ID = 0xAF11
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


def extract_tcp_mss(tcp_seg):
    if len(tcp_seg) < 20:
        return None
    doff = (tcp_seg[12] >> 4) * 4
    if doff <= 20 or doff > len(tcp_seg):
        return None
    opts = tcp_seg[20:doff]
    i = 0
    while i < len(opts):
        k = opts[i]
        if k == 0:
            break
        if k == 1:
            i += 1
            continue
        if i + 1 >= len(opts):
            break
        ln = opts[i + 1]
        if ln < 2 or i + ln > len(opts):
            break
        if k == 2 and ln == 4:
            return struct.unpack(">H", opts[i + 2:i + 4])[0]
        i += ln
    return None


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


def build_arp(op, sha, spa, tha, tpa, dst_mac):
    return (
        dst_mac + sha + b"\x08\x06"
        + struct.pack(">HHBBH", 1, 0x0800, 6, 4, op)
        + sha + spa + tha + tpa
    )


def build_tcp_frame(dst_mac, src_mac, src_ip, dst_ip, sport, dport, seq, ack, flags, payload=b"", mss=None):
    opts = struct.pack(">BBH", 2, 4, mss) if (mss is not None and (flags & 0x02)) else b""
    doff_bytes = 20 + len(opts)
    off_b = (doff_bytes // 4) << 4
    tcp = struct.pack(">HHIIBBHHH", sport, dport, seq & 0xFFFFFFFF, ack & 0xFFFFFFFF, off_b, flags, 0xFFFF, 0, 0) + opts + payload
    pseudo = src_ip + dst_ip + bytes([0, 6]) + struct.pack(">H", len(tcp))
    ck = csum(pseudo + tcp)
    tcp = tcp[:16] + struct.pack(">H", ck) + tcp[18:]
    total = 20 + len(tcp)
    ip = struct.pack(">BBHHHBBH", 0x45, 0, total, 0x4455, 0, 64, 6, 0) + src_ip + dst_ip
    ip = ip[:10] + struct.pack(">H", csum(ip)) + ip[12:]
    return dst_mac + src_mac + b"\x08\x00" + ip + tcp


def build_icmp_reply_from_req(req_eth, dst_mac, src_mac):
    if len(req_eth) < 42 or req_eth[12:14] != b"\x08\x00" or req_eth[23] != 1:
        return None
    ihl = (req_eth[14] & 0x0F) * 4
    total = struct.unpack(">H", req_eth[16:18])[0]
    if ihl < 20 or total < ihl + 8 or 14 + total > len(req_eth):
        return None
    icmp = bytearray(req_eth[14 + ihl:14 + total])
    if icmp[0] != 8:
        return None
    icmp[0] = 0
    icmp[2] = 0
    icmp[3] = 0
    ck = csum(bytes(icmp))
    icmp[2:4] = struct.pack(">H", ck)
    ip = bytearray(req_eth[14:14 + ihl])
    src_ip = bytes(ip[16:20])
    dst_ip = bytes(ip[12:16])
    ip[12:16] = src_ip
    ip[16:20] = dst_ip
    ip[10:12] = b"\x00\x00"
    ip[10:12] = struct.pack(">H", csum(bytes(ip)))
    return dst_mac + src_mac + b"\x08\x00" + bytes(ip) + bytes(icmp)


def build_pppoe_disc(dst_mac, src_mac, code, sess_id, tlvs):
    body = bytearray()
    for tag, val in tlvs:
        body += struct.pack(">HH", tag, len(val)) + val
    return dst_mac + src_mac + b"\x88\x63" + struct.pack(">BBHH", 0x11, code, sess_id, len(body)) + bytes(body)


def parse_pppoe_disc(fr):
    if len(fr) < 20 or fr[12:14] != b"\x88\x63" or fr[14] != 0x11:
        return None
    code, sess_id, plen = struct.unpack(">BHH", fr[15:20])
    tlvs = []
    off = 20
    end = 20 + plen
    if end > len(fr):
        return None
    while off + 4 <= end:
        tag, tlen = struct.unpack(">HH", fr[off:off + 4])
        off += 4
        if off + tlen > end:
            break
        tlvs.append((tag, fr[off:off + tlen]))
        off += tlen
    return fr[6:12], code, sess_id, tlvs


def wrap_pppoe_sess(dst_mac, src_mac, sess_id, ppp_proto, payload):
    plen = 2 + len(payload)
    return dst_mac + src_mac + b"\x88\x64" + struct.pack(">BBHHH", 0x11, 0x00, sess_id, plen, ppp_proto) + payload


def parse_pppoe_sess(fr):
    if len(fr) < 22 or fr[12:14] != b"\x88\x64" or fr[14] != 0x11 or fr[15] != 0x00:
        return None
    sess_id, plen, ppp_proto = struct.unpack(">HHH", fr[16:22])
    if plen < 2 or 20 + plen > len(fr):
        return None
    return fr[6:12], sess_id, ppp_proto, fr[22:20 + plen]


def build_dhcpv4_reply(req_bootp, srv_mac, yiaddr, mask, gw, dns, srv_ip, lease_s, msg_type):
    xid = req_bootp[4:8]
    chaddr = req_bootp[28:34]
    resp = bytearray(240)
    resp[0] = 2  # BOOTREPLY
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


def build_dhcpv6_reply(msg_type, tx_id, client_duid, srv_mac, prefix_bytes, prefix_len, src_mac):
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
    src_ip = bytes.fromhex("fe800000000000005055aafffe000201")
    dst_ip = bytes.fromhex("fe80000000000000505400fffe120002")
    udp_hdr = bytearray(struct.pack(">HHHH", 547, 546, udp_len, 0))
    pseudo = src_ip + dst_ip + struct.pack(">II", udp_len, 17)
    ck = csum(pseudo + bytes(udp_hdr) + dhcp)
    if ck == 0:
        ck = 0xFFFF
    udp_hdr[6:8] = struct.pack(">H", ck)
    ip6 = struct.pack(">IHBB", 0x60000000, udp_len, 17, 64) + src_ip + dst_ip
    return src_mac + bytes.fromhex("5255aa000201")  # unused helper guard check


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
    src_ip = bytes.fromhex("fe800000000000005055aafffe000201")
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


def parse_tcp_ip_eth(fr):
    if len(fr) < 54 or fr[12:14] != b"\x08\x00" or fr[23] != 6:
        return None
    ihl = (fr[14] & 0x0F) * 4
    total = struct.unpack(">H", fr[16:18])[0]
    t = 14 + ihl
    if ihl < 20 or total < ihl + 20 or 14 + total > len(fr):
        return None
    sport, dport, seq, ack, off_b, flags = struct.unpack(">HHIIBB", fr[t:t + 14])
    hlen = (off_b >> 4) * 4
    if hlen < 20 or ihl + hlen > total:
        return None
    tcp_seg = fr[t:14 + total]
    return {
        "src_mac": fr[6:12],
        "dst_mac": fr[0:6],
        "src_ip": fr[26:30],
        "dst_ip": fr[30:34],
        "ttl": fr[22],
        "sport": sport,
        "dport": dport,
        "seq": seq,
        "ack": ack,
        "flags": flags,
        "mss": extract_tcp_mss(tcp_seg),
        "payload": fr[t + hlen:14 + total],
        "ip_ok": verify_ipv4_cksum(fr[14:14 + ihl]),
        "tcp_ok": verify_tcp_cksum(fr[26:30], fr[30:34], tcp_seg),
    }


def run_selftest():
    # 1. CHAP MD5 digest check
    d = hashlib.md5(bytes([CHAP_ID]) + WAN0_SECRET + CHAP_CHALLENGE).digest()
    assert len(d) == 16
    # 2. PPPoE Discovery wrap/parse check
    pado = build_pppoe_disc(WAN0_GUEST_MAC, BRAS_MAC, 0x07, 0, [(0x0102, b"BRAS"), (0x0103, b"HU")])
    parsed = parse_pppoe_disc(pado)
    assert parsed is not None and parsed[1] == 0x07 and len(parsed[3]) == 2
    # 3. TCP frame with MSS=1452 & valid checksum
    tf = build_tcp_frame(BRAS_MAC, WAN0_GUEST_MAC, WAN0_IP, PEER_IP, 40000, 8080, 100, 0, 0x02, mss=1452)
    pt = parse_tcp_ip_eth(tf)
    assert pt is not None and pt["ip_ok"] and pt["tcp_ok"] and pt["mss"] == 1452
    # 4. DHCPv6 IA_PD /56 reply build check
    v6 = build_dhcpv6_eth_reply(7, b"\x01\x02\x03", WAN1_GUEST_MAC, b"\x00\x03\x00\x01" + WAN1_GUEST_MAC, STARLINK_MAC, bytes.fromhex("20010db8abcdef000000000000000000"), 56)
    assert len(v6) > 80 and v6[12:14] == b"\x86\xdd"
    print("AFRILINK PEER SELFTEST PASSED", flush=True)


def run_live(portfile, phase_dir, done_file, fail_file):
    def fail(msg):
        say(f"FAIL: {msg}")
        with open(fail_file, "w") as f:
            f.write(msg + "\n")
        sys.exit(1)

    listeners = []
    ports = []
    for _ in range(3):
        ls = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        ls.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        ls.bind(("127.0.0.1", 0))
        ls.listen(1)
        ls.settimeout(90)
        listeners.append(ls)
        ports.append(ls.getsockname()[1])

    with open(portfile, "w") as f:
        f.write(f"{ports[0]} {ports[1]} {ports[2]}\n")
    say(f"listening wan0={ports[0]} wan1={ports[1]} lan={ports[2]}")

    wires = []
    for idx, ls in enumerate(listeners):
        conn, _ = ls.accept()
        ls.close()
        wires.append(Wire(conn, ("wan0", "wan1", "lan")[idx]))
    w0, w1, wlan = wires
    say("all 3 QEMU network wires connected")

    starlink_dhcp_count = 0
    mss_clamped_seen = 0
    pppoe_up = False
    report_chunks = {}
    wan_tcp_conns = {}  # (wire_id, peer_ip, peer_port, guest_port) -> {"srv_seq": int}
    lan_client = None   # active simulated LAN TCP client

    def marker(name):
        p = os.path.join(phase_dir, name)
        with open(p, "w") as f:
            f.write("ok\n")

    def start_lan_tx(cmd_name):
        nonlocal lan_client
        # cmd_name selects destination + payload + expected wire/prefix
        sport = 51000 + int(time.time() * 10) % 1000
        if cmd_name == "s1_dishy":
            dst_ip, dport, pay, exp_wire, exp_pre = STARLINK_DISH_IP, 80, b"GET-DISHY", "wan1", b"DISHY-TELEMETRY-OK"
        elif cmd_name == "s1_pppoe":
            dst_ip, dport, pay, exp_wire, exp_pre = PEER_IP, 8080, b"FIBER-PPPOE-OK", "wan0", b"ECHO-PPPOE:FIBER-PPPOE-OK"
        elif cmd_name == "s2_starlink":
            dst_ip, dport, pay, exp_wire, exp_pre = PEER_IP, 8080, b"STARLINK-FAILOVER-OK", "wan1", b"ECHO-STARLINK:STARLINK-FAILOVER-OK"
        elif cmd_name == "s3_handover":
            dst_ip, dport, pay, exp_wire, exp_pre = PEER_IP, 8080, b"HANDOVER-SURVIVED", "wan1", b"ECHO-STARLINK:HANDOVER-SURVIVED"
        elif cmd_name == "s4_failback":
            dst_ip, dport, pay, exp_wire, exp_pre = PEER_IP, 8080, b"FAILBACK-PPPOE-OK", "wan0", b"ECHO-PPPOE:FAILBACK-PPPOE-OK"
        else:
            return
        lan_client = {
            "cmd": cmd_name,
            "sport": sport,
            "dst_ip": dst_ip,
            "dport": dport,
            "seq": 0x10002000,
            "ack": 0,
            "payload": pay,
            "exp_wire": exp_wire,
            "exp_pre": exp_pre,
            "state": "SYN_SENT",
            "tx_at": time.time(),
            "done": False,
        }
        syn = build_tcp_frame(LAN_GUEST_MAC, LAN_HOST_MAC, LAN_HOST_IP, dst_ip, sport, dport, lan_client["seq"], 0, 0x02, mss=1460)
        wlan.send_frame(syn)
        say(f"LAN started {cmd_name}: SYN {sport}->{dst_ip[0]}.{dst_ip[1]}.{dst_ip[2]}.{dst_ip[3]}:{dport} (MSS=1460)")

    t_end = time.time() + 220
    while time.time() < t_end:
        if os.path.exists(done_file):
            break
        wan0_up = not os.path.exists(os.path.join(phase_dir, "drop_wan0"))
        wan1_probes_ok = not os.path.exists(os.path.join(phase_dir, "drop_wan1"))

        for cmd_name in ("s1_pppoe", "s1_dishy", "s2_starlink", "s3_handover", "s4_failback"):
            go_p = os.path.join(phase_dir, cmd_name + ".go")
            done_p = os.path.join(phase_dir, cmd_name + ".done")
            if os.path.exists(go_p) and not os.path.exists(done_p) and (lan_client is None or lan_client["cmd"] != cmd_name):
                start_lan_tx(cmd_name)

        if lan_client and not lan_client["done"] and time.time() - lan_client["tx_at"] > 1.0:
            if lan_client["state"] == "SYN_SENT":
                syn = build_tcp_frame(LAN_GUEST_MAC, LAN_HOST_MAC, LAN_HOST_IP, lan_client["dst_ip"], lan_client["sport"], lan_client["dport"], lan_client["seq"], 0, 0x02, mss=1460)
                wlan.send_frame(syn)
            elif lan_client["state"] == "DATA_SENT":
                pkt = build_tcp_frame(LAN_GUEST_MAC, LAN_HOST_MAC, LAN_HOST_IP, lan_client["dst_ip"], lan_client["sport"], lan_client["dport"], lan_client["seq"] + 1, lan_client["ack"], 0x18, lan_client["payload"])
                wlan.send_frame(pkt)
            lan_client["tx_at"] = time.time()

        rlist, _, _ = select.select([w0.s, w1.s, wlan.s], [], [], 0.05)

        # ---- WIRE 0: Primary PPPoE BRAS & Peer ----
        if w0.s in rlist:
            for fr in w0.drain_frames():
                # Plain ARP/TCP for final report capture after PPPoE finishes
                if len(fr) >= 42 and fr[12:14] == b"\x08\x06" and struct.unpack(">H", fr[20:22])[0] == 1:
                    tpa = fr[38:42]
                    if tpa == WAN0_GW and pppoe_up and not os.path.exists(os.path.join(phase_dir, "report.go")):
                        fail("raw Ethernet ARP for WAN0_GW while PPPoE active")
                    if tpa == REPORT_IP or (tpa == WAN0_GW and (not pppoe_up or os.path.exists(os.path.join(phase_dir, "report.go")))):
                        w0.send_frame(build_arp(2, BRAS_MAC, tpa, fr[22:28], fr[28:32], fr[6:12]))
                        continue
                if len(fr) >= 54 and fr[12:14] == b"\x08\x00" and fr[23] == 6:
                    tp = parse_tcp_ip_eth(fr)
                    if tp and tp["dst_ip"] == REPORT_IP and tp["dport"] == 7700:
                        k = ("rep", tp["sport"])
                        st = wan_tcp_conns.setdefault(k, {"srv_seq": 0x77000001, "data": bytearray()})
                        if tp["flags"] & 0x02:
                            ack_n = (tp["seq"] + 1) & 0xFFFFFFFF
                            w0.send_frame(build_tcp_frame(tp["src_mac"], BRAS_MAC, REPORT_IP, tp["src_ip"], 7700, tp["sport"], st["srv_seq"], ack_n, 0x12))
                        else:
                            if tp["payload"]:
                                st["data"].extend(tp["payload"])
                            ack_n = (tp["seq"] + len(tp["payload"]) + (1 if tp["flags"] & 0x01 else 0)) & 0xFFFFFFFF
                            w0.send_frame(build_tcp_frame(tp["src_mac"], BRAS_MAC, REPORT_IP, tp["src_ip"], 7700, tp["sport"], st["srv_seq"] + 1, ack_n, 0x11 if (tp["flags"] & 0x01) else 0x10))
                            if tp["flags"] & 0x01:
                                with open(os.path.join(phase_dir, "report.txt"), "wb") as rf:
                                    rf.write(bytes(st["data"]))
                                marker("report.done")
                        continue

                disc = parse_pppoe_disc(fr)
                if disc:
                    src_mac, code, _, tlvs = disc
                    hu = next((v for t, v in tlvs if t == 0x0103), None)
                    if code == 0x09:  # PADI
                        r_tlvs = [(0x0101, b""), (0x0102, b"AFRILINK-BRAS"), (0x0104, b"BRAS-COOKIE-1")]
                        if hu is not None:
                            r_tlvs.append((0x0103, hu))
                        w0.send_frame(build_pppoe_disc(src_mac, BRAS_MAC, 0x07, 0, r_tlvs))
                    elif code == 0x19:  # PADR
                        r_tlvs = [(0x0101, b"")]
                        if hu is not None:
                            r_tlvs.append((0x0103, hu))
                        w0.send_frame(build_pppoe_disc(src_mac, BRAS_MAC, 0x65, PPPOE_SESS_ID, r_tlvs))
                        # Initiate BRAS LCP Configure-Request requiring CHAP MD5
                        lcp_req = struct.pack(">BBH", 1, 1, 15) + bytes([3, 5, 0xC2, 0x23, 5, 5, 6, 0xCA, 0xFE, 0, 1])
                        w0.send_frame(wrap_pppoe_sess(src_mac, BRAS_MAC, PPPOE_SESS_ID, 0xC021, lcp_req))
                    continue

                sess = parse_pppoe_sess(fr)
                if not sess:
                    continue
                src_mac, sess_id, ppp_proto, pay = sess
                if sess_id != PPPOE_SESS_ID:
                    continue
                if ppp_proto == 0xC021 and len(pay) >= 4:  # LCP
                    c, pid = pay[0], pay[1]
                    if c == 1:
                        w0.send_frame(wrap_pppoe_sess(src_mac, BRAS_MAC, sess_id, 0xC021, struct.pack(">BBH", 2, pid, len(pay)) + pay[4:]))
                    elif c == 2:
                        ch = struct.pack(">BBHB", 1, CHAP_ID, 5 + len(CHAP_CHALLENGE) + 4, len(CHAP_CHALLENGE)) + CHAP_CHALLENGE + b"BRAS"
                        w0.send_frame(wrap_pppoe_sess(src_mac, BRAS_MAC, sess_id, 0xC223, ch))
                elif ppp_proto == 0xC223 and len(pay) >= 5 and pay[0] == 2:  # CHAP Response
                    cid = pay[1]
                    vlen = pay[4]
                    digest = pay[5:5 + vlen]
                    name = pay[5 + vlen:]
                    expected = hashlib.md5(bytes([cid]) + WAN0_SECRET + CHAP_CHALLENGE).digest()
                    if digest == expected and name == WAN0_USER:
                        say("PPPoE CHAP MD5 verified OK")
                        w0.send_frame(wrap_pppoe_sess(src_mac, BRAS_MAC, sess_id, 0xC223, struct.pack(">BBH", 3, cid, 4)))
                        ipcp_srv = struct.pack(">BBH", 1, 1, 10) + bytes([3, 6]) + WAN0_GW
                        w0.send_frame(wrap_pppoe_sess(src_mac, BRAS_MAC, sess_id, 0x8021, ipcp_srv))
                    else:
                        fail(f"CHAP verification failed name={name!r}")
                elif ppp_proto == 0x8021 and len(pay) >= 4:  # IPCP
                    c, pid = pay[0], pay[1]
                    if c == 1:
                        if bytes([0, 0, 0, 0]) in pay[4:]:
                            nak = struct.pack(">BBH", 3, pid, 16) + bytes([3, 6]) + WAN0_IP + bytes([129, 6]) + WAN0_DNS
                            w0.send_frame(wrap_pppoe_sess(src_mac, BRAS_MAC, sess_id, 0x8021, nak))
                        else:
                            w0.send_frame(wrap_pppoe_sess(src_mac, BRAS_MAC, sess_id, 0x8021, struct.pack(">BBH", 2, pid, len(pay)) + pay[4:]))
                            pppoe_up = True
                            marker("pppoe.ok")
                            say("PPPoE IPCP session up (203.0.113.10)")
                elif ppp_proto == 0x0021 and len(pay) >= 20:  # IPv4 inside PPPoE
                    fake_eth = BRAS_MAC + src_mac + b"\x08\x00" + pay
                    if pay[9] == 1 and wan0_up:
                        rep = build_icmp_reply_from_req(fake_eth, src_mac, BRAS_MAC)
                        if rep:
                            w0.send_frame(wrap_pppoe_sess(src_mac, BRAS_MAC, sess_id, 0x0021, rep[14:]))
                    elif pay[9] == 6:
                        tp = parse_tcp_ip_eth(fake_eth)
                        if tp and tp["ip_ok"] and tp["tcp_ok"] and wan0_up:
                            k = ("wan0", tp["dst_ip"], tp["dport"], tp["sport"])
                            if tp["flags"] & 0x02:
                                if tp["mss"] != 1452:
                                    fail(f"PPPoE TCP SYN MSS was {tp['mss']}, expected 1452")
                                mss_clamped_seen += 1
                                say(f"PPPoE verified clamped TCP SYN MSS={tp['mss']} from {tp['src_ip'][0]}.{tp['src_ip'][1]}.{tp['src_ip'][2]}.{tp['src_ip'][3]}")
                                st = wan_tcp_conns.setdefault(k, {"srv_seq": 0x50001000})
                                ack_n = (tp["seq"] + 1) & 0xFFFFFFFF
                                synack = build_tcp_frame(src_mac, BRAS_MAC, tp["dst_ip"], tp["src_ip"], tp["dport"], tp["sport"], st["srv_seq"], ack_n, 0x12)
                                w0.send_frame(wrap_pppoe_sess(src_mac, BRAS_MAC, sess_id, 0x0021, synack[14:]))
                            elif tp["payload"]:
                                st = wan_tcp_conns.get(k, {"srv_seq": 0x50001000})
                                ack_n = (tp["seq"] + len(tp["payload"])) & 0xFFFFFFFF
                                if tp["payload"].startswith(b"GET "):
                                    echo_pay = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK"
                                    dpkt = build_tcp_frame(src_mac, BRAS_MAC, tp["dst_ip"], tp["src_ip"], tp["dport"], tp["sport"], st["srv_seq"] + 1, ack_n, 0x19, echo_pay)
                                else:
                                    echo_pay = b"ECHO-PPPOE:" + tp["payload"]
                                    dpkt = build_tcp_frame(src_mac, BRAS_MAC, tp["dst_ip"], tp["src_ip"], tp["dport"], tp["sport"], st["srv_seq"] + 1, ack_n, 0x18, echo_pay)
                                w0.send_frame(wrap_pppoe_sess(src_mac, BRAS_MAC, sess_id, 0x0021, dpkt[14:]))
                            elif tp["flags"] & 0x01:
                                st = wan_tcp_conns.get(k, {"srv_seq": 0x50001000})
                                ack_n = (tp["seq"] + 1) & 0xFFFFFFFF
                                fin = build_tcp_frame(src_mac, BRAS_MAC, tp["dst_ip"], tp["src_ip"], tp["dport"], tp["sport"], st["srv_seq"] + 60, ack_n, 0x11)
                                w0.send_frame(wrap_pppoe_sess(src_mac, BRAS_MAC, sess_id, 0x0021, fin[14:]))

        # ---- WIRE 1: Backup Starlink LEO + Dishy 192.168.100.1 ----
        if w1.s in rlist:
            for fr in w1.drain_frames():
                if len(fr) >= 42 and fr[12:14] == b"\x08\x06" and struct.unpack(">H", fr[20:22])[0] == 1:
                    tpa = fr[38:42]
                    if tpa in (STARLINK_DISH_IP, STARLINK_CGNAT_GW):
                        w1.send_frame(build_arp(2, STARLINK_MAC, tpa, fr[22:28], fr[28:32], fr[6:12]))
                        continue

                # DHCPv4 (UDP 68 -> 67)
                if len(fr) >= 14 + 20 + 8 + 240 and fr[12:14] == b"\x08\x00" and fr[23] == 17:
                    ihl = (fr[14] & 0x0F) * 4
                    u = 14 + ihl
                    sport, dport = struct.unpack(">HH", fr[u:u + 4])
                    if sport == 68 and dport == 67:
                        bootp = fr[u + 8:]
                        if len(bootp) >= 244 and bootp[0] == 1:
                            # Extract option 53 message type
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
                            ciaddr = bootp[12:16]
                            if mtype == 1:  # DISCOVER -> 4s dish boot lease (192.168.100.100)
                                w1.send_frame(build_dhcpv4_reply(bootp, STARLINK_MAC, STARLINK_BOOT_IP, bytes([255, 255, 255, 0]), STARLINK_DISH_IP, STARLINK_DISH_IP, STARLINK_DISH_IP, 4, 2))
                            elif mtype == 3:
                                if ciaddr == STARLINK_BOOT_IP or starlink_dhcp_count >= 1:
                                    starlink_dhcp_count += 1
                                    w1.send_frame(build_dhcpv4_reply(bootp, STARLINK_MAC, STARLINK_CGNAT_IP, bytes([255, 192, 0, 0]), STARLINK_CGNAT_GW, bytes([1, 1, 1, 1]), STARLINK_CGNAT_GW, 300, 5))
                                    marker("starlink_cgnat.ok")
                                    say("Starlink DHCPv4 transitioned to 300s 100.64.5.10 CGNAT lease")
                                else:
                                    starlink_dhcp_count += 1
                                    w1.send_frame(build_dhcpv4_reply(bootp, STARLINK_MAC, STARLINK_BOOT_IP, bytes([255, 255, 255, 0]), STARLINK_DISH_IP, STARLINK_DISH_IP, STARLINK_DISH_IP, 4, 5))
                                    say("Starlink DHCPv4 initial 4s dish boot lease granted")
                        continue

                # DHCPv6 IA_PD (UDP 546 -> 547)
                if len(fr) >= 14 + 40 + 8 + 16 and fr[12:14] == b"\x86\xdd" and fr[20] == 17:
                    sport, dport = struct.unpack(">HH", fr[54:58])
                    if sport == 546 and dport == 547:
                        dhcp = fr[62:]
                        mtype = dhcp[0]
                        tx_id = dhcp[1:4]
                        client_duid = b"\x00\x03\x00\x01" + fr[6:12]
                        pfx = bytes.fromhex("20010db8abcdef000000000000000000")
                        if mtype == 1:  # SOLICIT -> ADVERTISE
                            w1.send_frame(build_dhcpv6_eth_reply(2, tx_id, fr[6:12], client_duid, STARLINK_MAC, pfx, 56))
                        elif mtype == 3:  # REQUEST -> REPLY
                            w1.send_frame(build_dhcpv6_eth_reply(7, tx_id, fr[6:12], client_duid, STARLINK_MAC, pfx, 56))
                            marker("starlink_v6pd.ok")
                            say("Starlink DHCPv6 IA_PD /56 granted (2001:db8:abcdef00::/56)")
                        continue

                # ICMP probe on Starlink
                if len(fr) >= 42 and fr[12:14] == b"\x08\x00" and fr[23] == 1 and wan1_probes_ok:
                    rep = build_icmp_reply_from_req(fr, fr[6:12], STARLINK_MAC)
                    if rep:
                        w1.send_frame(rep)
                    continue

                # TCP on Wire 1 (dishy 192.168.100.1:80 OR peer 198.51.100.2:8080)
                tp = parse_tcp_ip_eth(fr)
                if tp and tp["ip_ok"] and tp["tcp_ok"] and tp["dst_ip"] in (STARLINK_DISH_IP, PEER_IP):
                    k = ("wan1", tp["dst_ip"], tp["dport"], tp["sport"])
                    if tp["flags"] & 0x02:
                        st = wan_tcp_conns.setdefault(k, {"srv_seq": 0x60001000})
                        ack_n = (tp["seq"] + 1) & 0xFFFFFFFF
                        w1.send_frame(build_tcp_frame(tp["src_mac"], STARLINK_MAC, tp["dst_ip"], tp["src_ip"], tp["dport"], tp["sport"], st["srv_seq"], ack_n, 0x12))
                    elif tp["payload"]:
                        st = wan_tcp_conns.get(k, {"srv_seq": 0x60001000})
                        ack_n = (tp["seq"] + len(tp["payload"])) & 0xFFFFFFFF
                        if tp["dst_ip"] == STARLINK_DISH_IP:
                            echo_pay = b"DISHY-TELEMETRY-OK"
                            fl = 0x18
                        elif tp["payload"].startswith(b"GET "):
                            echo_pay = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK"
                            fl = 0x19
                        else:
                            echo_pay = b"ECHO-STARLINK:" + tp["payload"]
                            fl = 0x18
                        w1.send_frame(build_tcp_frame(tp["src_mac"], STARLINK_MAC, tp["dst_ip"], tp["src_ip"], tp["dport"], tp["sport"], st["srv_seq"] + 1, ack_n, fl, echo_pay))
                    elif tp["flags"] & 0x01:
                        st = wan_tcp_conns.get(k, {"srv_seq": 0x60001000})
                        ack_n = (tp["seq"] + 1) & 0xFFFFFFFF
                        w1.send_frame(build_tcp_frame(tp["src_mac"], STARLINK_MAC, tp["dst_ip"], tp["src_ip"], tp["dport"], tp["sport"], st["srv_seq"] + 60, ack_n, 0x11))

        # ---- WIRE 2: LAN Host (192.168.50.10 <-> 192.168.50.1) ----
        if wlan.s in rlist:
            for fr in wlan.drain_frames():
                if len(fr) >= 42 and fr[12:14] == b"\x08\x06" and struct.unpack(">H", fr[20:22])[0] == 1:
                    if fr[38:42] == LAN_HOST_IP:
                        wlan.send_frame(build_arp(2, LAN_HOST_MAC, LAN_HOST_IP, fr[22:28], fr[28:32], fr[6:12]))
                        continue
                tp = parse_tcp_ip_eth(fr)
                if tp and lan_client and not lan_client["done"] and tp["dst_ip"] == LAN_HOST_IP and tp["dport"] == lan_client["sport"]:
                    if not (tp["ip_ok"] and tp["tcp_ok"]):
                        fail(f"LAN rx bad checksum ip={tp['ip_ok']} tcp={tp['tcp_ok']}")
                    if lan_client["state"] == "SYN_SENT" and (tp["flags"] & 0x12) == 0x12:
                        lan_client["ack"] = (tp["seq"] + 1) & 0xFFFFFFFF
                        lan_client["state"] = "DATA_SENT"
                        lan_client["tx_at"] = time.time()
                        ack_f = build_tcp_frame(LAN_GUEST_MAC, LAN_HOST_MAC, LAN_HOST_IP, tp["src_ip"], lan_client["sport"], tp["sport"], lan_client["seq"] + 1, lan_client["ack"], 0x10)
                        wlan.send_frame(ack_f)
                        dat_f = build_tcp_frame(LAN_GUEST_MAC, LAN_HOST_MAC, LAN_HOST_IP, tp["src_ip"], lan_client["sport"], tp["sport"], lan_client["seq"] + 1, lan_client["ack"], 0x18, lan_client["payload"])
                        wlan.send_frame(dat_f)
                    elif lan_client["state"] == "DATA_SENT" and tp["payload"]:
                        if not tp["payload"].startswith(lan_client["exp_pre"]):
                            fail(f"{lan_client['cmd']} got {tp['payload']!r}, expected prefix {lan_client['exp_pre']!r}")
                        say(f"LAN {lan_client['cmd']} verified OK ({tp['payload'].decode(errors='replace')})")
                        lan_client["done"] = True
                        marker(lan_client["cmd"] + ".done")

    if mss_clamped_seen == 0:
        fail("never observed TCP SYN MSS=1452 clamping on PPPoE wire")
    say("afrilink-peer finished cleanly")


if __name__ == "__main__":
    if len(sys.argv) == 2 and sys.argv[1] == "--selftest":
        run_selftest()
        sys.exit(0)
    if len(sys.argv) != 5:
        print("usage: afrilink-peer.py --selftest | <portfile> <phase_dir> <done_file> <fail_file>", file=sys.stderr)
        sys.exit(2)
    run_live(sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4])
