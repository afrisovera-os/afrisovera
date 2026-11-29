#!/usr/bin/env python3
"""Deterministic Ethernet/DHCP/ARP/TCP/UDP peer over QEMU -netdev socket for scripts/pc-afrihost-test.sh.

Supports:
  --selftest                             Offline self-check of frame/HTTP/DNS builders and parsers.
  <portfile> <gofile> <donefile>         Serve DHCP/ARP at boot; after <gofile> exists, run HTTP/1.1,
                                         ACME HTTP-01, traversal/smuggling/dotfile/slowloris, and
                                         concurrent authoritative DNS tests against 10.0.2.15:80 and :53.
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
        self.s.settimeout(0.05)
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


def build_tcp_frame(dst_mac, sport, dport, seq, ack, flags, payload=b""):
    tcp = struct.pack(">HHIIBBHHH", sport, dport, seq & 0xFFFFFFFF, ack & 0xFFFFFFFF, 0x50, flags, 0xFFFF, 0, 0) + payload
    pseudo = PEER_IP + GUEST_IP + bytes([0, 6]) + struct.pack(">H", len(tcp))
    ck = csum(pseudo + tcp)
    tcp = tcp[:16] + struct.pack(">H", ck) + tcp[18:]
    total = 20 + len(tcp)
    ip = struct.pack(">BBHHHBBH", 0x45, 0, total, 0x3344, 0, 64, 6, 0) + PEER_IP + GUEST_IP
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
    return fr[26:30], sport, dport, seq, ack, flags, fr[t + hlen:14 + total]


def parse_tcp_win(fr):
    if len(fr) < 54 or fr[12:14] != b"\x08\x00" or fr[23] != 6:
        return None
    t = 14 + (fr[14] & 0x0F) * 4
    if len(fr) < t + 16:
        return None
    return struct.unpack(">H", fr[t + 14:t + 16])[0]


def maybe_answer_boot(wire, fr, guest_mac_box):
    if len(fr) < 14:
        return False
    if guest_mac_box[0] is None and fr[6:12] != PEER_MAC:
        guest_mac_box[0] = fr[6:12]
    # ARP request
    if fr[12:14] == b"\x08\x06" and len(fr) >= 42:
        op = (fr[20] << 8) | fr[21]
        if op == 1:
            sha = fr[22:28]
            tpa = fr[38:42]
            guest_mac_box[0] = sha
            wire.send_frame(build_arp_reply(sha, tpa))
            return True
    # DHCP DISCOVER/REQUEST (UDP 68 -> 67)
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
                bootp[0] = 2  # BOOTREPLY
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
    return False


def make_dns_query(qid, qname, qtype, flags=0x0100, qdcount=1):
    hdr = struct.pack(">HHHHHH", qid, flags, qdcount, 0, 0, 0)
    if qdcount == 0:
        return hdr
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
    qid, flags, qd, an, ns, ar = struct.unpack(">HHHHHH", pkt[:12])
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
        rtype, rclass, ttl, rdlen = struct.unpack(">HHIH", pkt[pos:pos + 10])
        pos += 10
        rdata = pkt[pos:pos + rdlen]
        pos += rdlen
        answers.append((rtype, rdata))
    return {"id": qid, "qr": qr, "aa": aa, "ra": ra, "rcode": rcode, "answers": answers}


class TcpConn:
    def __init__(self, wire, guest_mac, sport):
        self.wire = wire
        self.guest_mac = guest_mac
        self.sport = sport
        self.dport = 80
        self.seq = 0x2000_0000 + (sport & 0xFFFF)
        self.ack = 0
        self.rx = bytearray()
        self.peer_fin = False
        self.peer_rst = False
        self.established = False

    def connect(self, extra_frames):
        self.wire.send_frame(build_tcp_frame(self.guest_mac, self.sport, self.dport, self.seq, 0, 0x02))
        self.seq = (self.seq + 1) & 0xFFFFFFFF
        deadline = time.time() + 6.0
        while time.time() < deadline:
            fr = self.wire.recv_frame()
            if fr is False:
                raise RuntimeError("wire closed")
            if fr is None:
                continue
            if maybe_answer_boot(self.wire, fr, [self.guest_mac]):
                continue
            t = parse_tcp(fr)
            if t and t[1] == self.dport and t[2] == self.sport:
                _, _, _, gseq, gack, flags, _ = t
                if (flags & 0x12) == 0x12 and gack == self.seq:
                    win = parse_tcp_win(fr)
                    assert win is not None and 0 < win <= 9216, "unexpected SYN/ACK window %r" % (win,)
                    self.ack = (gseq + 1) & 0xFFFFFFFF
                    self.wire.send_frame(build_tcp_frame(self.guest_mac, self.sport, self.dport, self.seq, self.ack, 0x10))
                    self.established = True
                    return
            extra_frames.append(fr)
        raise TimeoutError("SYN/ACK timeout for sport=%d" % self.sport)

    def send(self, data):
        off = 0
        while off < len(data):
            chunk = data[off:off + 1024]
            self.wire.send_frame(build_tcp_frame(self.guest_mac, self.sport, self.dport, self.seq, self.ack, 0x18, chunk))
            self.seq = (self.seq + len(chunk)) & 0xFFFFFFFF
            off += len(chunk)

    def feed(self, fr):
        t = parse_tcp(fr)
        if not t or t[1] != self.dport or t[2] != self.sport:
            return False
        _, _, _, gseq, gack, flags, payload = t
        if flags & 0x04:
            self.peer_rst = True
            return True
        if payload:
            if gseq == self.ack:
                self.rx.extend(payload)
                self.ack = (self.ack + len(payload)) & 0xFFFFFFFF
            self.wire.send_frame(build_tcp_frame(self.guest_mac, self.sport, self.dport, self.seq, self.ack, 0x10))
        if (flags & 0x01) and not self.peer_fin:
            self.peer_fin = True
            self.ack = (self.ack + 1) & 0xFFFFFFFF
            self.wire.send_frame(build_tcp_frame(self.guest_mac, self.sport, self.dport, self.seq, self.ack, 0x11))
        return True

    def close(self):
        if not self.peer_fin and not self.peer_rst:
            self.wire.send_frame(build_tcp_frame(self.guest_mac, self.sport, self.dport, self.seq, self.ack, 0x11))
            self.seq = (self.seq + 1) & 0xFFFFFFFF


def parse_http_one(buf, is_head=False):
    end = buf.find(b"\r\n\r\n")
    if end < 0:
        return None
    head_bytes = bytes(buf[:end])
    lines = head_bytes.split(b"\r\n")
    status_line = lines[0].decode("ascii", errors="replace")
    parts = status_line.split(" ", 2)
    status = int(parts[1])
    headers = {}
    for ln in lines[1:]:
        if b":" in ln:
            k, v = ln.split(b":", 1)
            headers[k.decode("ascii").lower()] = v.decode("ascii").strip()
    cl = int(headers.get("content-length", "0"))
    body_need = 0 if is_head else cl
    total = end + 4 + body_need
    if len(buf) < total:
        return None
    body = bytes(buf[end + 4:total])
    del buf[:total]
    return status, headers, body


def recv_http(conn, is_head=False, timeout=8.0, extra_frames=None):
    deadline = time.time() + timeout
    while time.time() < deadline:
        parsed = parse_http_one(conn.rx, is_head=is_head)
        if parsed is not None:
            return parsed
        if conn.peer_rst or conn.peer_fin:
            parsed = parse_http_one(conn.rx, is_head=is_head)
            if parsed is not None:
                return parsed
            raise RuntimeError("peer closed before complete response (buf=%r)" % bytes(conn.rx[:120]))
        fr = conn.wire.recv_frame()
        if fr is False:
            raise RuntimeError("wire closed")
        if fr is None:
            continue
        if maybe_answer_boot(conn.wire, fr, [conn.guest_mac]):
            continue
        if not conn.feed(fr) and extra_frames is not None:
            extra_frames.append(fr)
    raise TimeoutError("HTTP response timeout (buf=%r)" % bytes(conn.rx[:120]))


def run_dns_suite(wire, guest_mac, slow_conn=None):
    sport_base = 55100
    cases = [
        ("A www.afrisovera.local", 0x1001, "www.afrisovera.local", 1, 0x0100, 1),
        ("AAAA www.afrisovera.local", 0x1002, "www.afrisovera.local", 28, 0x0100, 1),
        ("TXT _acme-challenge.afrisovera.local", 0x1003, "_acme-challenge.afrisovera.local", 16, 0x0100, 1),
        ("NXDOMAIN missing.afrisovera.local", 0x1004, "missing.afrisovera.local", 1, 0x0100, 1),
        ("REFUSED example.com", 0x1005, "example.com", 1, 0x0100, 1),
        ("FORMERR qdcount=0", 0x1006, "", 1, 0x0100, 0),
    ]
    results = {}
    for idx, (label, qid, name, qtype, flags, qdc) in enumerate(cases):
        sport = sport_base + idx
        pkt = make_dns_query(qid, name, qtype, flags=flags, qdcount=qdc)
        wire.send_frame(build_udp_frame(guest_mac, sport, 53, pkt))
        deadline = time.time() + 5.0
        got = None
        while time.time() < deadline:
            fr = wire.recv_frame()
            if fr is False:
                raise RuntimeError("wire closed during DNS")
            if fr is None:
                continue
            if maybe_answer_boot(wire, fr, [guest_mac]):
                continue
            if slow_conn is not None and slow_conn.feed(fr):
                continue
            u = parse_udp(fr)
            if u and u[2] == 53 and u[3] == sport:
                got = parse_dns_reply(u[4])
                break
        if got is None or got["id"] != qid:
            raise RuntimeError("DNS failed for %s: %r" % (label, got))
        results[label] = got
        say("DNS %s -> rcode=%d aa=%d ra=%d an=%d" % (label, got["rcode"], got["aa"], got["ra"], len(got["answers"])))

    r_a = results["A www.afrisovera.local"]
    assert r_a["qr"] == 1 and r_a["aa"] == 1 and r_a["ra"] == 0 and r_a["rcode"] == 0
    assert (1, bytes([10, 0, 2, 15])) in r_a["answers"]

    r_aaaa = results["AAAA www.afrisovera.local"]
    assert r_aaaa["aa"] == 1 and r_aaaa["ra"] == 0 and r_aaaa["rcode"] == 0
    assert (28, bytes.fromhex("20010db8000000000000000000000001")) in r_aaaa["answers"]

    r_txt = results["TXT _acme-challenge.afrisovera.local"]
    assert r_txt["aa"] == 1 and r_txt["ra"] == 0 and r_txt["rcode"] == 0
    assert any(rt == 16 and b"valid-acme-token-0123" in rd for rt, rd in r_txt["answers"])

    r_nx = results["NXDOMAIN missing.afrisovera.local"]
    assert r_nx["aa"] == 1 and r_nx["ra"] == 0 and r_nx["rcode"] == 3

    r_ref = results["REFUSED example.com"]
    assert r_ref["aa"] == 0 and r_ref["ra"] == 0 and r_ref["rcode"] == 5

    r_fe = results["FORMERR qdcount=0"]
    assert r_fe["ra"] == 0 and r_fe["rcode"] == 1

    # Off-subnet DNS query routed back via DHCP_GW (PEER_MAC) to 192.0.2.10
    off_src = bytes([192, 0, 2, 10])
    off_sport = sport_base + len(cases)
    off_qid = 0x1099
    pkt = make_dns_query(off_qid, "www.afrisovera.local", 1, flags=0x0100, qdcount=1)
    wire.send_frame(build_udp_frame(guest_mac, off_sport, 53, pkt, src_ip=off_src))
    deadline = time.time() + 5.0
    off_got = None
    while time.time() < deadline:
        fr = wire.recv_frame()
        if fr is False:
            raise RuntimeError("wire closed during off-subnet DNS")
        if fr is None:
            continue
        if maybe_answer_boot(wire, fr, [guest_mac]):
            continue
        if slow_conn is not None and slow_conn.feed(fr):
            continue
        u = parse_udp(fr)
        if u and u[1] == off_src and u[2] == 53 and u[3] == off_sport:
            off_got = parse_dns_reply(u[4])
            break
    if off_got is None or off_got["id"] != off_qid:
        raise RuntimeError("off-subnet DNS failed: %r" % (off_got,))
    assert off_got["qr"] == 1 and off_got["aa"] == 1 and off_got["ra"] == 0 and off_got["rcode"] == 0
    assert (1, bytes([10, 0, 2, 15])) in off_got["answers"]
    say("DNS off-subnet 192.0.2.10 via DHCP_GW -> rcode=0 aa=1 an=%d" % len(off_got["answers"]))


def run_selftest():
    q = make_dns_query(0x4242, "www.afrisovera.local", 1)
    assert len(q) > 12
    assert parse_dns_reply(q)["qr"] == 0
    raw = b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nX-Frame-Options: DENY\r\n\r\nabc"
    buf = bytearray(raw)
    st, hdrs, body = parse_http_one(buf)
    assert st == 200 and hdrs["x-frame-options"] == "DENY" and body == b"abc" and len(buf) == 0
    say("afrihost-peer selftest OK")


def main():
    if len(sys.argv) == 2 and sys.argv[1] == "--selftest":
        run_selftest()
        return 0
    if len(sys.argv) != 5:
        print("usage: afrihost-peer.py <portfile> <gofile> <donefile> <failfile>", file=sys.stderr)
        return 2

    portfile, gofile, donefile, failfile = sys.argv[1:5]
    srv = socket.create_server(("127.0.0.1", 0))
    srv.settimeout(60.0)
    with open(portfile, "w") as f:
        f.write(str(srv.getsockname()[1]))
    say("listening wire port %d" % srv.getsockname()[1])

    conn_sock, _ = srv.accept()
    srv.close()
    wire = Wire(conn_sock)
    guest_mac = [None]

    try:
        # Pump DHCP + ARP continuously until guest prints ready and pc-afrihost-test creates gofile.
        wait_start = time.time()
        while not os.path.exists(gofile):
            if time.time() - wait_start > 90.0:
                raise TimeoutError("timed out waiting for gofile")
            fr = wire.recv_frame()
            if fr is False:
                raise RuntimeError("wire closed before gofile")
            if fr is not None:
                maybe_answer_boot(wire, fr, guest_mac)

        if guest_mac[0] is None:
            # Probe guest MAC via ARP who-has 10.0.2.15
            arp_req = (
                b"\xff\xff\xff\xff\xff\xff" + PEER_MAC + b"\x08\x06"
                + struct.pack(">HHBBH", 1, 0x0800, 6, 4, 1)
                + PEER_MAC + PEER_IP + b"\x00\x00\x00\x00\x00\x00" + GUEST_IP
            )
            wire.send_frame(arp_req)
            for _ in range(100):
                fr = wire.recv_frame()
                if fr is not None and fr is not False:
                    maybe_answer_boot(wire, fr, guest_mac)
                    if guest_mac[0] is not None:
                        break
        assert guest_mac[0] is not None, "never learned guest MAC"
        gmac = guest_mac[0]
        say("guest MAC %s ready; starting wire test matrix" % gmac.hex(":"))

        sport = 51000
        extra = []

        # 1. GET /
        c = TcpConn(wire, gmac, sport); sport += 1
        c.connect(extra)
        c.send(b"GET / HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n")
        st, hdrs, body = recv_http(c, False, extra_frames=extra)
        assert st == 200 and body == b"<h1>AfriHost OK</h1>\n"
        assert hdrs.get("x-content-type-options") == "nosniff"
        assert hdrs.get("x-frame-options") == "DENY"
        assert "content-security-policy" in hdrs
        c.close()
        say("HTTP 1: GET / -> 200 OK + security headers")

        # 2. HEAD /index.html
        c = TcpConn(wire, gmac, sport); sport += 1
        c.connect(extra)
        c.send(b"HEAD /index.html HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n")
        st, hdrs, body = recv_http(c, True, extra_frames=extra)
        assert st == 200 and hdrs.get("content-length") == "21" and body == b""
        c.close()
        say("HTTP 2: HEAD /index.html -> 200 OK (0 body bytes)")

        # 3. Multi-chunk 12 KiB uncached file + ACME HTTP-01 on ONE keep-alive connection
        want_big = bytes(ord("A") + ((i // 256) % 26) for i in range(12288))
        c = TcpConn(wire, gmac, sport); sport += 1
        c.connect(extra)
        c.send(b"GET /chunked.bin HTTP/1.1\r\nHost: afrisovera.local\r\n\r\n")
        st, hdrs, body = recv_http(c, False, timeout=12.0, extra_frames=extra)
        assert st == 200 and body == want_big, "chunked.bin mismatch len=%d" % len(body)
        c.send(b"GET /.well-known/acme-challenge/valid-token_0123456789abcdef HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n")
        st2, _, body2 = recv_http(c, False, extra_frames=extra)
        assert st2 == 200 and body2 == b"valid-token_0123456789abcdef.afrihost-thumbprint\n"
        c.close()
        say("HTTP 3: keep-alive 12 KiB uncached stream + ACME HTTP-01 -> 200 OK")

        # 4. Security negative matrix (traversal, dotfiles, invalid ACME, smuggling, subdir, method)
        neg_cases = [
            ("dotdot", b"GET /../etc/passwd HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n", (403,)),
            ("pct2e", b"GET /%2e%2e/secret HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n", (403,)),
            ("dblpct", b"GET /%252e%252e/secret HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n", (400, 403, 404)),
            ("bslash", b"GET /\\secret HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n", (400,)),
            ("dotenv", b"GET /.env HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n", (403,)),
            ("dotgit", b"GET /.git/config HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n", (403,)),
            ("wksec", b"GET /.well-known/secret HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n", (403,)),
            ("acmeshort", b"GET /.well-known/acme-challenge/short HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n", (403,)),
            ("acmetrav", b"GET /.well-known/acme-challenge/../x HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n", (403,)),
            ("subdir", b"GET /subdir HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n", (404,)),
            ("smuggle_te_cl", b"GET / HTTP/1.1\r\nHost: afrisovera.local\r\nTransfer-Encoding: chunked\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", (400,)),
            ("te_only", b"GET / HTTP/1.1\r\nHost: afrisovera.local\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n", (501,)),
            ("post", b"POST / HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n", (405,)),
        ]
        for label, req, allowed in neg_cases:
            c = TcpConn(wire, gmac, sport); sport += 1
            c.connect(extra)
            c.send(req)
            st, _, _ = recv_http(c, False, extra_frames=extra)
            assert st in allowed, "%s got %d expected %r" % (label, st, allowed)
            c.close()
        say("HTTP 4: all %d negative security/smuggling/dotfile/traversal cases refused" % len(neg_cases))

        # 5. Half-open SYN flood survival: 8 uncompleted SYNs must not starve a real GET /
        for idx in range(8):
            flood_port = 52000 + idx
            wire.send_frame(build_tcp_frame(gmac, flood_port, 80, 0x3000_0000 + idx, 0, 0x02))
        c = TcpConn(wire, gmac, sport); sport += 1
        c.connect(extra)
        c.send(b"GET / HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n")
        st, _, body = recv_http(c, False, extra_frames=extra)
        assert st == 200 and body == b"<h1>AfriHost OK</h1>\n"
        c.close()
        say("HTTP 5: survived 8 half-open SYN frames -> GET / 200 OK")

        # 6. Delayed-ACK srv_conn_send (hold ACK 300 ms while guest sends HTTP response)
        c = TcpConn(wire, gmac, sport); sport += 1
        c.connect(extra)
        c.send(b"GET / HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n")
        hold_frames = []
        wait_deadline = time.time() + 4.0
        hold_deadline = None
        while True:
            now = time.time()
            limit = hold_deadline if hold_deadline is not None else wait_deadline
            if now >= limit:
                break
            fr = wire.recv_frame()
            if fr is False:
                raise RuntimeError("wire closed during delayed-ACK hold")
            if fr is None:
                continue
            if maybe_answer_boot(wire, fr, [gmac]):
                continue
            t = parse_tcp(fr)
            if t and t[1] == c.dport and t[2] == c.sport:
                if t[6]:
                    hold_frames.append(fr)
                    if hold_deadline is None:
                        hold_deadline = time.time() + 0.30
                elif t[5] & 0x05:
                    hold_frames.append(fr)
            else:
                extra.append(fr)
        assert hold_deadline is not None, "delayed-ACK test never saw response segment"
        for fr in hold_frames:
            c.feed(fr)
        st, _, body = recv_http(c, False, extra_frames=extra)
        assert st == 200 and body == b"<h1>AfriHost OK</h1>\n"
        c.close()
        say("HTTP 6: 300 ms delayed-ACK srv_conn_send -> 200 OK")

        # 7. Slowloris 5,000 ms header deadline + concurrent DNS authoritative suite
        slow = TcpConn(wire, gmac, sport); sport += 1
        slow.connect(extra)
        slow.send(b"GET / HTTP/1.1\r\nHost: afrisovera.local\r\n")
        run_dns_suite(wire, gmac, slow_conn=slow)
        st_slow, _, _ = recv_http(slow, False, timeout=9.0, extra_frames=extra)
        assert st_slow == 408, "expected 408 slowloris timeout, got %d" % st_slow
        slow.close()
        say("HTTP 7: slowloris -> 408 Request Timeout (with concurrent DNS passing mid-wait)")

        with open(donefile, "w") as f:
            f.write("PASS\n")
        say("AFRIHOST PEER PASS")
        return 0
    except Exception as exc:
        say("AFRIHOST PEER FAIL: %r" % (exc,))
        with open(failfile, "w") as f:
            f.write(repr(exc) + "\n")
        return 1
    finally:
        try:
            conn_sock.close()
        except Exception:
            pass


if __name__ == "__main__":
    sys.exit(main())
