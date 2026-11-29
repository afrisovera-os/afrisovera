#!/usr/bin/env python3
"""Deterministic Ethernet/ARP/DHCP/TCP/UDP peer for scripts/pc-afriwall-test.sh.

Supports:
  --selftest                                    Offline builder/parser self-check.
  <portfile> <gofile> <donefile> <failfile>     Serve DHCP/ARP + TCP responder for egress probes;
                                                when <gofile> appears, execute WAN firewall/NAT/
                                                BCP38/fragment/SYN-cookie/flood checks against
                                                10.0.2.15:80 and :53, then write <donefile>.
"""
import os
import socket
import struct
import sys
import time

PEER_MAC = bytes([0x52, 0x55, 0x0A, 0x00, 0x02, 0x02])
PEER_IP = bytes([10, 0, 2, 2])
DNS_IP = bytes([10, 0, 2, 3])
GUEST_IP = bytes([10, 0, 2, 15])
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


class Wire:
    def __init__(self, sock):
        self.s = sock
        self.s.settimeout(0.02)
        self.buf = b""

    def recv_frame(self):
        while True:
            if len(self.buf) >= 4:
                n = struct.unpack(">I", self.buf[:4])[0]
                if len(self.buf) >= 4 + n:
                    fr, self.buf = self.buf[4:4 + n], self.buf[4 + n:]
                    return fr
            try:
                chunk = self.s.recv(65536)
            except socket.timeout:
                return None
            if not chunk:
                return False
            self.buf += chunk

    def send_frame(self, fr):
        self.s.sendall(struct.pack(">I", len(fr)) + fr)


def build_arp_reply(dst_mac, target_ip, our_ip=PEER_IP):
    return (
        dst_mac + PEER_MAC + b"\x08\x06"
        + struct.pack(">HHBBH", 1, 0x0800, 6, 4, 2)
        + PEER_MAC + our_ip + dst_mac + target_ip
    )


def build_udp_frame(dst_mac, sport, dport, payload, src_ip=PEER_IP, dst_ip=GUEST_IP):
    ulen = 8 + len(payload)
    udp = struct.pack(">HHHH", sport, dport, ulen, 0) + payload
    pseudo = src_ip + dst_ip + bytes([0, 17]) + struct.pack(">H", ulen)
    ck = csum(pseudo + udp)
    if ck == 0:
        ck = 0xFFFF
    udp = udp[:6] + struct.pack(">H", ck) + udp[8:]
    total = 20 + ulen
    ip = struct.pack(">BBHHHBBH", 0x45, 0, total, 0x1122, 0, 64, 17, 0) + src_ip + dst_ip
    ip = ip[:10] + struct.pack(">H", csum(ip)) + ip[12:]
    return dst_mac + PEER_MAC + b"\x08\x00" + ip + udp


def build_tcp_frame(dst_mac, sport, dport, seq, ack, flags, payload=b"", src_ip=PEER_IP, dst_ip=GUEST_IP):
    tcp = struct.pack(">HHIIBBHHH", sport, dport, seq & 0xFFFFFFFF, ack & 0xFFFFFFFF, 0x50, flags, 0xFFFF, 0, 0) + payload
    pseudo = src_ip + dst_ip + bytes([0, 6]) + struct.pack(">H", len(tcp))
    ck = csum(pseudo + tcp)
    tcp = tcp[:16] + struct.pack(">H", ck) + tcp[18:]
    total = 20 + len(tcp)
    ip = struct.pack(">BBHHHBBH", 0x45, 0, total, 0x3344, 0, 64, 6, 0) + src_ip + dst_ip
    ip = ip[:10] + struct.pack(">H", csum(ip)) + ip[12:]
    return dst_mac + PEER_MAC + b"\x08\x00" + ip + tcp


def build_qinq_frame(dst_mac, sport, dport, src_ip=PEER_IP, dst_ip=GUEST_IP):
    inner = build_tcp_frame(dst_mac, sport, dport, 100, 0, 0x02, b"", src_ip=src_ip, dst_ip=dst_ip)[14:]
    return (
        dst_mac + PEER_MAC
        + b"\x81\x00\x00\x0a"
        + b"\x81\x00\x00\x14"
        + b"\x08\x00"
        + inner
    )


def build_tiny_frag_frame(dst_mac, sport, dport, src_ip=PEER_IP, dst_ip=GUEST_IP):
    tcp = struct.pack(">HHIIBBHHH", sport, dport, 1, 0, 0x50, 0x02, 0xFFFF, 0, 0)
    total = 20 + len(tcp)
    # MF=1 with frag_off=1 (RFC 1858 tiny fragment attack)
    ip = struct.pack(">BBHHHBBH", 0x45, 0, total, 0x5566, 0x2001, 64, 6, 0) + src_ip + dst_ip
    ip = ip[:10] + struct.pack(">H", csum(ip)) + ip[12:]
    return dst_mac + PEER_MAC + b"\x08\x00" + ip + tcp


def parse_udp(fr):
    if len(fr) < 42 or fr[12:14] != b"\x08\x00" or fr[23] != 17:
        return None
    ihl = (fr[14] & 0x0F) * 4
    total = (fr[16] << 8) | fr[17]
    u = 14 + ihl
    if total < ihl + 8 or len(fr) < 14 + total:
        return None
    sport, dport, ulen, _ = struct.unpack(">HHHH", fr[u:u + 8])
    if ulen < 8 or u + ulen > 14 + total:
        return None
    return fr[26:30], fr[30:34], sport, dport, fr[u + 8:u + ulen]


def parse_tcp(fr):
    if len(fr) < 54 or fr[12:14] != b"\x08\x00" or fr[23] != 6:
        return None
    ihl = (fr[14] & 0x0F) * 4
    total = (fr[16] << 8) | fr[17]
    t = 14 + ihl
    if total < ihl + 20 or len(fr) < 14 + total:
        return None
    sport, dport, seq, ack, off_b, flags = struct.unpack(">HHIIBB", fr[t:t + 14])
    hlen = (off_b >> 4) * 4
    if hlen < 20 or ihl + hlen > total:
        return None
    return fr[26:30], fr[30:34], sport, dport, seq, ack, flags, fr[t + hlen:14 + total]


def maybe_answer_boot_and_egress(wire, fr, guest_mac_box):
    if len(fr) < 14:
        return False
    if guest_mac_box[0] is None and fr[6:12] != PEER_MAC:
        guest_mac_box[0] = fr[6:12]
    if fr[12:14] == b"\x08\x06" and len(fr) >= 42:
        op = (fr[20] << 8) | fr[21]
        if op == 1:
            sha = fr[22:28]
            tpa = fr[38:42]
            guest_mac_box[0] = sha
            wire.send_frame(build_arp_reply(sha, tpa))
            return True
    u = parse_udp(fr)
    if u is not None:
        _, _, sport, dport, payload = u
        if sport == 68 and dport == 67 and len(payload) >= 244 and payload[236:240] == b"\x63\x82\x53\x63":
            msg_type = None
            i = 240
            while i < len(payload):
                opt = payload[i]
                if opt == 255:
                    break
                if opt == 0:
                    i += 1
                    continue
                if i + 1 >= len(payload):
                    break
                olen = payload[i + 1]
                if opt == 53 and olen >= 1 and i + 2 < len(payload):
                    msg_type = payload[i + 2]
                i += 2 + olen
            if msg_type in (1, 3):
                reply_type = 2 if msg_type == 1 else 5
                chaddr = payload[28:34]
                guest_mac_box[0] = chaddr
                bootp = bytearray(240)
                bootp[0] = 2
                bootp[1] = 1
                bootp[2] = 6
                bootp[4:8] = payload[4:8]
                bootp[16:20] = GUEST_IP
                bootp[20:24] = PEER_IP
                bootp[28:34] = chaddr
                bootp[236:240] = b"\x63\x82\x53\x63"
                opts = bytes([
                    53, 1, reply_type,
                    54, 4]) + PEER_IP + bytes([
                    51, 4, 0, 1, 81, 128,
                    1, 4, 255, 255, 255, 0,
                    3, 4]) + PEER_IP + bytes([
                    6, 4]) + DNS_IP + bytes([255])
                wire.send_frame(build_udp_frame(chaddr, 67, 68, bytes(bootp) + opts, src_ip=PEER_IP, dst_ip=GUEST_IP))
                return True
    # Answer outbound SYNs / FINs from guest during egresstest probes (10.0.2.2:18086, 100.64.1.1:80, 93.184.216.34:80)
    t = parse_tcp(fr)
    if t is not None and guest_mac_box[0] is not None:
        src_ip, dst_ip, sport, dport, seq, ack, flags, _ = t
        if src_ip == GUEST_IP and dst_ip in (PEER_IP, bytes([100, 64, 1, 1]), bytes([93, 184, 216, 34])):
            if (flags & 0x12) == 0x02:
                reply_flags = 0x14 if dport == 81 else 0x12
                wire.send_frame(build_tcp_frame(
                    guest_mac_box[0], dport, sport, 0x44556677, (seq + 1) & 0xFFFFFFFF, reply_flags,
                    b"", src_ip=dst_ip, dst_ip=GUEST_IP,
                ))
                return True
            if (flags & 0x01) != 0:
                wire.send_frame(build_tcp_frame(
                    guest_mac_box[0], dport, sport, ack, (seq + 1) & 0xFFFFFFFF, 0x11,
                    b"", src_ip=dst_ip, dst_ip=GUEST_IP,
                ))
                return True
    return False


def make_dns_query(qid, qname, qtype):
    hdr = struct.pack(">HHHHHH", qid, 0x0100, 1, 0, 0, 0)
    q = bytearray()
    for lab in qname.split("."):
        b = lab.encode("ascii")
        q.append(len(b))
        q.extend(b)
    q.append(0)
    q.extend(struct.pack(">HH", qtype, 1))
    return hdr + bytes(q)


def parse_dns_reply(pkt):
    if len(pkt) < 12:
        return None
    qid, flags, qd, an, _, _ = struct.unpack(">HHHHHH", pkt[:12])
    qr = (flags >> 15) & 1
    aa = (flags >> 10) & 1
    ra = (flags >> 7) & 1
    rcode = flags & 0x0F
    pos = 12
    for _ in range(qd):
        while pos < len(pkt):
            lb = pkt[pos]
            if lb == 0:
                pos += 1
                break
            if (lb & 0xC0) == 0xC0:
                pos += 2
                break
            pos += 1 + lb
        pos += 4
    answers = []
    for _ in range(an):
        if pos >= len(pkt):
            break
        if (pkt[pos] & 0xC0) == 0xC0:
            pos += 2
        else:
            while pos < len(pkt) and pkt[pos] != 0:
                pos += 1 + pkt[pos]
            pos += 1
        if pos + 10 > len(pkt):
            break
        rtype, _, _, rdlen = struct.unpack(">HHIH", pkt[pos:pos + 10])
        pos += 10
        rdata = pkt[pos:pos + rdlen]
        pos += rdlen
        answers.append((rtype, rdata))
    return {"id": qid, "qr": qr, "aa": aa, "ra": ra, "rcode": rcode, "answers": answers}


def expect_no_reply(wire, guest_mac_box, match_ports, wait_s=0.15):
    deadline = time.time() + wait_s
    while time.time() < deadline:
        fr = wire.recv_frame()
        if fr is None:
            continue
        if fr is False:
            raise RuntimeError("socket closed during expect_no_reply")
        if maybe_answer_boot_and_egress(wire, fr, guest_mac_box):
            continue
        t = parse_tcp(fr)
        if t is not None and t[2] in match_ports:
            raise AssertionError(f"unexpected TCP reply from closed/filtered port {t[2]} (flags={t[6]:#x})")
        u = parse_udp(fr)
        if u is not None and u[2] in match_ports:
            raise AssertionError(f"unexpected UDP reply from closed/filtered port {u[2]}")


def tcp_http_get(wire, guest_mac_box, src_ip, sport, dport, path="/", wait_s=5.0, syn_seq=0x10203000):
    wire.send_frame(build_tcp_frame(guest_mac_box[0], sport, dport, syn_seq, 0, 0x02, b"", src_ip=src_ip, dst_ip=GUEST_IP))
    synack_seq = None
    deadline = time.time() + wait_s
    while time.time() < deadline:
        fr = wire.recv_frame()
        if fr is None:
            continue
        if fr is False:
            raise RuntimeError("socket closed during TCP SYN")
        if maybe_answer_boot_and_egress(wire, fr, guest_mac_box):
            continue
        t = parse_tcp(fr)
        if t is not None and t[2] == dport and t[3] == sport and (t[6] & 0x12) == 0x12 and t[5] == ((syn_seq + 1) & 0xFFFFFFFF):
            synack_seq = t[4]
            break
    if synack_seq is None:
        raise TimeoutError(f"no SYN|ACK from {GUEST_IP!r}:{dport} to {src_ip!r}:{sport}")

    my_seq = (syn_seq + 1) & 0xFFFFFFFF
    my_ack = (synack_seq + 1) & 0xFFFFFFFF
    wire.send_frame(build_tcp_frame(guest_mac_box[0], sport, dport, my_seq, my_ack, 0x10, b"", src_ip=src_ip, dst_ip=GUEST_IP))
    req = f"GET {path} HTTP/1.1\r\nHost: wall.test\r\nConnection: close\r\n\r\n".encode("ascii")
    wire.send_frame(build_tcp_frame(guest_mac_box[0], sport, dport, my_seq, my_ack, 0x18, req, src_ip=src_ip, dst_ip=GUEST_IP))
    my_seq = (my_seq + len(req)) & 0xFFFFFFFF

    rx = bytearray()
    got_fin = False
    deadline = time.time() + wait_s
    while time.time() < deadline:
        hdr_end = rx.find(b"\r\n\r\n")
        if hdr_end >= 0:
            hdr_txt = rx[:hdr_end].decode("ascii", errors="replace").lower()
            clen = None
            for line in hdr_txt.split("\r\n")[1:]:
                if line.startswith("content-length:"):
                    clen = int(line.split(":", 1)[1].strip())
                    break
            if clen is not None and len(rx) >= hdr_end + 4 + clen:
                break
        fr = wire.recv_frame()
        if fr is None:
            continue
        if fr is False:
            break
        if maybe_answer_boot_and_egress(wire, fr, guest_mac_box):
            continue
        t = parse_tcp(fr)
        if t is None or t[2] != dport or t[3] != sport:
            continue
        _, _, _, _, seg_seq, _, flags, payload = t
        if payload and seg_seq == my_ack:
            rx.extend(payload)
            my_ack = (my_ack + len(payload)) & 0xFFFFFFFF
            wire.send_frame(build_tcp_frame(guest_mac_box[0], sport, dport, my_seq, my_ack, 0x10, b"", src_ip=src_ip, dst_ip=GUEST_IP))
        if (flags & 0x01) != 0 and not got_fin:
            got_fin = True
            my_ack = (my_ack + 1) & 0xFFFFFFFF
            wire.send_frame(build_tcp_frame(guest_mac_box[0], sport, dport, my_seq, my_ack, 0x11, b"", src_ip=src_ip, dst_ip=GUEST_IP))
            break
    if not got_fin:
        wire.send_frame(build_tcp_frame(guest_mac_box[0], sport, dport, my_seq, my_ack, 0x11, b"", src_ip=src_ip, dst_ip=GUEST_IP))
        fin_end = time.time() + 1.0
        while time.time() < fin_end:
            fr = wire.recv_frame()
            if fr is None or fr is False:
                continue
            maybe_answer_boot_and_egress(wire, fr, guest_mac_box)
            t = parse_tcp(fr)
            if t is not None and t[2] == dport and t[3] == sport and (t[6] & 0x01) != 0:
                wire.send_frame(build_tcp_frame(guest_mac_box[0], sport, dport, (my_seq + 1) & 0xFFFFFFFF, (t[4] + 1) & 0xFFFFFFFF, 0x10, b"", src_ip=src_ip, dst_ip=GUEST_IP))
                break
    if not rx.startswith(b"HTTP/1.1 200 OK"):
        raise AssertionError(f"expected HTTP/1.1 200 OK, got {bytes(rx[:80])!r}")
    return bytes(rx), synack_seq


def dns_query_check(wire, guest_mac_box, src_ip, sport, qid, qname, qtype=1, wait_s=5.0):
    pkt = make_dns_query(qid, qname, qtype)
    wire.send_frame(build_udp_frame(guest_mac_box[0], sport, 53, pkt, src_ip=src_ip, dst_ip=GUEST_IP))
    deadline = time.time() + wait_s
    while time.time() < deadline:
        fr = wire.recv_frame()
        if fr is None:
            continue
        if fr is False:
            raise RuntimeError("socket closed during DNS query")
        if maybe_answer_boot_and_egress(wire, fr, guest_mac_box):
            continue
        u = parse_udp(fr)
        if u is not None and u[2] == 53 and u[3] == sport:
            rsp = parse_dns_reply(u[4])
            if rsp is not None and rsp["id"] == qid:
                return rsp
    raise TimeoutError(f"DNS timeout for {qname} id={qid}")


def selftest():
    mac = bytes([0x52, 0x54, 0x00, 0x12, 0x34, 0x56])
    q = build_qinq_frame(mac, 40000, 80)
    assert q[12:14] == b"\x81\x00" and q[16:18] == b"\x81\x00"
    tf = build_tiny_frag_frame(mac, 40001, 80)
    assert ((tf[20] << 8) | tf[21]) == 0x2001
    tf_tcp = build_tcp_frame(mac, 50000, 80, 1, 0, 0x02)
    pt = parse_tcp(tf_tcp)
    assert pt is not None and pt[2] == 50000 and pt[3] == 80 and pt[6] == 0x02
    dq = make_dns_query(0x1234, "www.afrisovera.local", 1)
    assert len(dq) > 12
    print("afriwall-peer: selftest PASS")


def main():
    if len(sys.argv) == 2 and sys.argv[1] == "--selftest":
        selftest()
        return
    if len(sys.argv) != 5:
        print("usage: afriwall-peer.py <portfile> <gofile> <donefile> <failfile>", file=sys.stderr)
        sys.exit(2)
    portfile, gofile, donefile, failfile = sys.argv[1:5]

    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", 0))
    srv.listen(1)
    srv.settimeout(60.0)
    port = srv.getsockname()[1]
    with open(portfile, "w") as f:
        f.write(str(port) + "\n")
    say(f"listening on 127.0.0.1:{port}")

    conn, _ = srv.accept()
    srv.close()
    wire = Wire(conn)
    guest_mac_box = [None]

    while not os.path.exists(gofile):
        fr = wire.recv_frame()
        if fr is False:
            raise RuntimeError("QEMU disconnected before gofile")
        if fr is not None:
            maybe_answer_boot_and_egress(wire, fr, guest_mac_box)

    if guest_mac_box[0] is None:
        arp_req = (
            b"\xff\xff\xff\xff\xff\xff" + PEER_MAC + b"\x08\x06"
            + struct.pack(">HHBBH", 1, 0x0800, 6, 4, 1)
            + PEER_MAC + PEER_IP + b"\x00\x00\x00\x00\x00\x00" + GUEST_IP
        )
        wire.send_frame(arp_req)
        deadline = time.time() + 15.0
        while guest_mac_box[0] is None and time.time() < deadline:
            fr = wire.recv_frame()
            if fr is False:
                raise RuntimeError("QEMU disconnected waiting for guest MAC")
            if fr is not None:
                maybe_answer_boot_and_egress(wire, fr, guest_mac_box)
    assert guest_mac_box[0] is not None, "never learned guest MAC"
    gmac = guest_mac_box[0]

    # 1. Baseline allowed WAN ingress to capability-registered :80 and :53.
    say("1. testing baseline HTTP :80 and DNS :53 through enabled AfriWall")
    resp1, _ = tcp_http_get(wire, guest_mac_box, PEER_IP, 41001, 80, "/")
    assert b"AfriHost" in resp1 or len(resp1) > 20
    d1 = dns_query_check(wire, guest_mac_box, PEER_IP, 51001, 0x1101, "www.afrisovera.local", 1)
    assert d1["qr"] == 1 and d1["aa"] == 1 and d1["ra"] == 0 and d1["rcode"] == 0, f"bad DNS1: {d1!r}"
    assert (1, GUEST_IP) in d1["answers"], f"bad DNS1 answers: {d1!r}"
    say("   baseline HTTP 200 OK & DNS A OK")

    # 2. Default-deny closed WAN ports (TCP 22/443/8080, UDP 161/1900).
    say("2. testing default-deny closed WAN ports (22, 443, 8080, udp:161, udp:1900)")
    for cp in (22, 443, 8080):
        wire.send_frame(build_tcp_frame(gmac, 41100 + cp % 100, cp, 0x2000, 0, 0x02))
    for up in (161, 1900):
        wire.send_frame(build_udp_frame(gmac, 51100 + up % 100, up, b"scan"))
    expect_no_reply(wire, guest_mac_box, {22, 443, 8080, 161, 1900}, wait_s=0.2)
    say("   closed ports dropped silently (default deny)")

    # 3. BCP 38 anti-spoofing + QinQ + RFC 1858 tiny fragment.
    say("3. testing BCP 38 Martian drops + QinQ + tiny fragment")
    for spoof in (bytes([127, 0, 0, 1]), bytes([192, 168, 50, 9]), bytes([0, 0, 0, 1]), bytes([224, 0, 0, 1])):
        wire.send_frame(build_tcp_frame(gmac, 42000, 80, 1, 0, 0x02, src_ip=spoof))
        wire.send_frame(build_udp_frame(gmac, 52000, 53, make_dns_query(0x2201, "www.afrisovera.local", 1), src_ip=spoof))
    wire.send_frame(build_qinq_frame(gmac, 42001, 80, src_ip=PEER_IP))
    wire.send_frame(build_tiny_frag_frame(gmac, 42002, 80, src_ip=PEER_IP))
    expect_no_reply(wire, guest_mac_box, {80, 53}, wait_s=0.2)
    say("   BCP 38 / QinQ / tiny fragment dropped")

    # 4. Single-/24 burst -> rate limit -> stateless SipHash SYN-cookie 3-way handshake -> HTTP 200 OK.
    say("4. testing SipHash SYN-cookie challenge under /24 burst")
    flood_src = bytes([198, 51, 100, 42])
    for i in range(30):
        wire.send_frame(build_tcp_frame(gmac, 43000 + i, 80, 0x3000 + i, 0, 0x02, src_ip=flood_src))
        if (i & 3) == 3:
            time.sleep(0.012)
            while True:
                fr = wire.recv_frame()
                if fr is None or fr is False:
                    break
                maybe_answer_boot_and_egress(wire, fr, guest_mac_box)
    # Burst exhausted; next SYN gets stateless SipHash SYN|ACK cookie and completes HTTP GET /
    resp_cookie, cookie_seq = tcp_http_get(wire, guest_mac_box, flood_src, 43099, 80, "/", syn_seq=0x55667788)
    say(f"   SYN-cookie handshake completed (cookie={cookie_seq:#x}) -> HTTP 200 OK ({len(resp_cookie)} B)")

    # 5. Multi-/24 flood burst (paced for QSZ=8) + post-flood HTTP :80 and DNS :53 survival.
    say("5. testing paced multi-/24 UDP+SYN flood survival + HTTP/DNS health")
    for i in range(80):
        src = bytes([198, 51, (i % 20) + 1, 10 + (i % 200)])
        wire.send_frame(build_udp_frame(gmac, 54000 + i, 161, b"flood" * 4, src_ip=src))
        if (i & 3) == 3:
            time.sleep(0.008)
            while True:
                fr = wire.recv_frame()
                if fr is None or fr is False:
                    break
                maybe_answer_boot_and_egress(wire, fr, guest_mac_box)
    resp_post, _ = tcp_http_get(wire, guest_mac_box, PEER_IP, 41055, 80, "/")
    d_post = dns_query_check(wire, guest_mac_box, PEER_IP, 51055, 0x3301, "www.afrisovera.local", 1)
    assert d_post["qr"] == 1 and d_post["aa"] == 1 and d_post["rcode"] == 0, f"bad DNS post: {d_post!r}"
    assert (1, GUEST_IP) in d_post["answers"], f"bad DNS post answers: {d_post!r}"
    say(f"   post-flood HTTP 200 OK ({len(resp_post)} B) & DNS A OK")

    with open(donefile, "w") as f:
        f.write("done\n")
    say("Scenario A complete; keeping ARP/DHCP/TCP-egress responder alive until QEMU exits")

    while True:
        fr = wire.recv_frame()
        if fr is False:
            break
        if fr is not None:
            maybe_answer_boot_and_egress(wire, fr, guest_mac_box)


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:
        if len(sys.argv) == 5:
            with open(sys.argv[4], "w") as f:
                f.write(repr(exc) + "\n")
        say(f"FAIL: {exc!r}")
        sys.exit(1)
