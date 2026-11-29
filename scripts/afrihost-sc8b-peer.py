#!/usr/bin/env python3
"""Deterministic Ethernet/DHCP/ARP/TCP/TLS1.3/WebDAV peer over QEMU -netdev socket
for scripts/pc-afrihost-sc8b-test.sh.

Modes:
  --selftest
  --mode main       <portfile> <gofile> <donefile> <failfile> <cert_pem> <drive_key_hex>
  --mode persist    <portfile> <gofile> <donefile> <failfile> <cert_pem> <drive_key_hex>
  --mode unsetclock <portfile> <gofile> <donefile> <failfile> <cert_pem> <drive_key_hex>
  --mode trial      <portfile> <gofile> <donefile> <failfile> <cert_pem> <drive_key_hex>
  --mode unmounted  <portfile> <gofile> <donefile> <failfile>
"""
import argparse
import base64
import hashlib
import hmac
import os
import socket
import ssl
import struct
import sys
import time
import xml.etree.ElementTree as ET

PEER_MAC = bytes([0x52, 0x55, 0x0A, 0x00, 0x02, 0x02])
PEER_IP = bytes([10, 0, 2, 2])
DNS_IP = bytes([10, 0, 2, 3])
GUEST_IP = bytes([10, 0, 2, 15])
T0 = time.time()

RIGHT_READ = 1
RIGHT_WRITE = 2
RIGHT_DELETE = 4
RIGHT_LIST = 8
ALL_RIGHTS = RIGHT_READ | RIGHT_WRITE | RIGHT_DELETE | RIGHT_LIST


def say(msg):
    print("[%7.3fs] %s" % (time.time() - T0, msg), flush=True)


def sign_share_token(secret32, bucket, rel_path, rights_mask, expires_unix):
    assert len(secret32) == 32
    msg = (
        b"AFRIDRIVE-TOK-V1\x00"
        + struct.pack("<QBB", expires_unix, rights_mask, len(bucket))
        + bucket
        + struct.pack("<B", len(rel_path))
        + rel_path
    )
    mac = hmac.new(secret32, msg, hashlib.sha256).digest()
    raw = struct.pack("<BBQ", 1, rights_mask, expires_unix) + mac
    assert len(raw) == 42
    return base64.urlsafe_b64encode(raw).decode("ascii").rstrip("=")


def make_payload_256k():
    # Deterministic 262,144-byte payload checked across upload, GET, share-token GET, and cold reboot.
    pattern = bytes((i * 73 + (i >> 8) * 19 + 0x3D) & 0xFF for i in range(4096))
    return pattern * 64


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
        self.s.settimeout(0.03)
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
    sport, dport, seq, ack, off_b, flags, win = struct.unpack(">HHIIBBH", fr[t:t + 16])
    hlen = (off_b >> 4) * 4
    if hlen < 20 or ihl + hlen > total:
        return None
    return fr[26:30], sport, dport, seq, ack, flags, win, fr[t + hlen:14 + total]


def maybe_answer_boot(wire, fr, guest_mac_box):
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
    return False


class TcpConn:
    def __init__(self, wire, guest_mac, sport, dport=443):
        self.wire = wire
        self.guest_mac = guest_mac
        self.sport = sport
        self.dport = dport
        self.seq = 0x4000_0000 + (sport & 0xFFFF)
        self.guest_ack = self.seq
        self.guest_win = 4096
        self.ack = 0
        self.rx = bytearray()
        self.peer_fin = False
        self.peer_rst = False

    def connect(self, timeout=8.0):
        self.wire.send_frame(build_tcp_frame(self.guest_mac, self.sport, self.dport, self.seq, 0, 0x02))
        self.seq = (self.seq + 1) & 0xFFFFFFFF
        deadline = time.time() + timeout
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
                _, _, _, gseq, gack, flags, win, _ = t
                if (flags & 0x12) == 0x12 and gack == self.seq:
                    self.guest_ack = gack
                    self.guest_win = win
                    self.ack = (gseq + 1) & 0xFFFFFFFF
                    self.wire.send_frame(build_tcp_frame(self.guest_mac, self.sport, self.dport, self.seq, self.ack, 0x10))
                    return
                if flags & 0x04:
                    self.peer_rst = True
                    raise RuntimeError("peer reset during connect")
        raise TimeoutError("SYN/ACK timeout sport=%d dport=%d" % (self.sport, self.dport))

    def feed(self, fr):
        t = parse_tcp(fr)
        if not t or t[1] != self.dport or t[2] != self.sport:
            return False
        _, _, _, gseq, gack, flags, win, payload = t
        if gack != 0:
            self.guest_ack = gack
        self.guest_win = win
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

    def pump_once(self):
        fr = self.wire.recv_frame()
        if fr is False:
            raise RuntimeError("wire closed")
        if fr is None:
            return False
        if maybe_answer_boot(self.wire, fr, [self.guest_mac]):
            return True
        self.feed(fr)
        return True

    def send(self, data):
        off = 0
        while off < len(data):
            chunk = data[off:off + 1024]
            in_flight = (self.seq - self.guest_ack) & 0xFFFFFFFF
            if self.guest_win < len(chunk) or in_flight >= min(self.guest_win, 2048):
                deadline = time.time() + 10.0
                last_probe = time.time()
                while self.guest_win < len(chunk) or ((self.seq - self.guest_ack) & 0xFFFFFFFF) >= min(self.guest_win, 2048):
                    if self.peer_rst or self.peer_fin:
                        return
                    if time.time() >= deadline:
                        raise TimeoutError("TCP send window wait timeout (in_flight=%d win=%d)" % ((self.seq - self.guest_ack) & 0xFFFFFFFF, self.guest_win))
                    if self.guest_win < len(chunk) and time.time() - last_probe >= 0.05:
                        # RFC 9293 zero-window probe at seq - 1 so guest replies with fresh win without altering stream
                        self.wire.send_frame(build_tcp_frame(self.guest_mac, self.sport, self.dport, (self.seq - 1) & 0xFFFFFFFF, self.ack, 0x10, b"\x00"))
                        last_probe = time.time()
                    self.pump_once()
            self.wire.send_frame(build_tcp_frame(self.guest_mac, self.sport, self.dport, self.seq, self.ack, 0x18, chunk))
            self.seq = (self.seq + len(chunk)) & 0xFFFFFFFF
            off += len(chunk)
            # Drain any immediate ACK/RST frames.
            while True:
                fr = self.wire.recv_frame()
                if not fr or fr is False:
                    break
                if not maybe_answer_boot(self.wire, fr, [self.guest_mac]):
                    self.feed(fr)
                if self.peer_rst or self.peer_fin:
                    return

    def recv_some(self, timeout=8.0):
        deadline = time.time() + timeout
        while time.time() < deadline:
            if self.rx:
                out = bytes(self.rx)
                self.rx.clear()
                return out
            if self.peer_rst or self.peer_fin:
                return b""
            fr = self.wire.recv_frame()
            if fr is False:
                raise RuntimeError("wire closed")
            if fr is None:
                continue
            if maybe_answer_boot(self.wire, fr, [self.guest_mac]):
                continue
            self.feed(fr)
        raise TimeoutError("TCP recv timeout")

    def close(self):
        if not self.peer_fin and not self.peer_rst:
            self.wire.send_frame(build_tcp_frame(self.guest_mac, self.sport, self.dport, self.seq, self.ack, 0x11))
            self.seq = (self.seq + 1) & 0xFFFFFFFF


class TlsClient:
    def __init__(self, tcp_conn, ctx, server_hostname="afrisovera.local"):
        self.tcp = tcp_conn
        self.in_bio = ssl.MemoryBIO()
        self.out_bio = ssl.MemoryBIO()
        self.ssl = ctx.wrap_bio(self.in_bio, self.out_bio, server_hostname=server_hostname)
        self.plain = bytearray()

    def _flush_out(self):
        data = self.out_bio.read()
        if data:
            self.tcp.send(data)

    def handshake(self, timeout=10.0):
        deadline = time.time() + timeout
        while time.time() < deadline:
            try:
                self.ssl.do_handshake()
                self._flush_out()
                return
            except ssl.SSLWantReadError:
                self._flush_out()
                chunk = self.tcp.recv_some(timeout=max(0.2, deadline - time.time()))
                if not chunk:
                    raise ssl.SSLError("EOF during TLS handshake")
                self.in_bio.write(chunk)
        raise TimeoutError("TLS handshake timeout")

    def send_all(self, data):
        off = 0
        while off < len(data):
            if self.tcp.peer_fin or self.tcp.peer_rst:
                break
            chunk = data[off:off + 4096]
            n = self.ssl.write(chunk)
            self._flush_out()
            off += n

    def recv_http(self, is_head=False, timeout=20.0):
        deadline = time.time() + timeout
        while time.time() < deadline:
            parsed = parse_http_one(self.plain, is_head=is_head)
            if parsed is not None:
                return parsed
            try:
                dec = self.ssl.read(16384)
                if dec:
                    self.plain.extend(dec)
                    continue
                raise EOFError("TLS EOF")
            except ssl.SSLWantReadError:
                chunk = self.tcp.recv_some(timeout=max(0.2, deadline - time.time()))
                if not chunk:
                    parsed = parse_http_one(self.plain, is_head=is_head)
                    if parsed is not None:
                        return parsed
                    raise EOFError("peer closed TLS before complete HTTP response (buf=%r)" % bytes(self.plain[:120]))
                self.in_bio.write(chunk)
        raise TimeoutError("TLS HTTP response timeout")

    def close(self):
        try:
            self.ssl.unwrap()
        except Exception:
            pass
        try:
            self._flush_out()
        except Exception:
            pass
        self.tcp.close()


def parse_http_one(buf, is_head=False):
    end = buf.find(b"\r\n\r\n")
    if end < 0:
        return None
    head_bytes = bytes(buf[:end])
    lines = head_bytes.split(b"\r\n")
    status = int(lines[0].decode("ascii", errors="replace").split(" ", 2)[1])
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


def plain_http_req(wire, gmac, sport, port, req_bytes, is_head=False):
    c = TcpConn(wire, gmac, sport, dport=port)
    c.connect()
    c.send(req_bytes)
    buf = bytearray()
    deadline = time.time() + 8.0
    while time.time() < deadline:
        chunk = c.recv_some(timeout=max(0.2, deadline - time.time()))
        if not chunk:
            parsed = parse_http_one(buf, is_head=is_head)
            if parsed is not None:
                c.close()
                return parsed
            raise RuntimeError("plain HTTP peer closed early (buf=%r)" % bytes(buf[:120]))
        buf.extend(chunk)
        parsed = parse_http_one(buf, is_head=is_head)
        if parsed is not None:
            c.close()
            return parsed
    raise TimeoutError("plain HTTP timeout (buf=%r)" % bytes(buf[:120]))


def tls_ctx_v13(cert_pem):
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.load_verify_locations(cafile=cert_pem)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.maximum_version = ssl.TLSVersion.TLSv1_3
    ctx.check_hostname = True
    return ctx


def tls_req(wire, gmac, sport, ctx, req_bytes, is_head=False, timeout=25.0):
    c = TcpConn(wire, gmac, sport, dport=443)
    c.connect()
    t = TlsClient(c, ctx)
    t.handshake()
    assert t.ssl.version() == "TLSv1.3", "expected TLSv1.3 got %r" % (t.ssl.version(),)
    t.send_all(req_bytes)
    st, hdrs, body = t.recv_http(is_head=is_head, timeout=timeout)
    t.close()
    return st, hdrs, body


def bootstrap_wire(wire, gofile):
    guest_mac = [None]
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
    return guest_mac[0]


def run_selftest():
    assert ALL_RIGHTS == 15
    tok = sign_share_token(bytes([0x99] * 32), b"docs", b"hello.bin", RIGHT_READ, 1900000000)
    assert len(tok) == 56
    data = make_payload_256k()
    assert len(data) == 262144
    buf = bytearray(b"HTTP/1.1 207 Multi-Status\r\nContent-Length: 10\r\n\r\n<D:a/></D>")
    st, _, body = parse_http_one(buf)
    assert st == 207 and body == b"<D:a/></D>"
    say("afrihost-sc8b-peer selftest OK")


def run_main(wire, gmac, cert_pem, drive_key):
    ctx13 = tls_ctx_v13(cert_pem)
    sport = 53000
    owner_tok = sign_share_token(drive_key, b"docs", b"", ALL_RIGHTS, 1950000000)

    # 1. Port 80: ACME HTTP-01 + 301 redirect
    st, _, body = plain_http_req(
        wire, gmac, sport, 80,
        b"GET /.well-known/acme-challenge/sc8b-acme-token-0123456789abcd HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n",
    ); sport += 1
    assert st == 200 and body == b"sc8b-acme-token-0123456789abcd.thumbprint-sc8b\n", (st, body)
    st, hdrs, _ = plain_http_req(
        wire, gmac, sport, 80,
        b"GET / HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n",
    ); sport += 1
    assert st == 301 and hdrs.get("location", "").startswith("https://afrisovera.local/"), (st, hdrs)
    say("PASS 1: :80 ACME HTTP-01 200 OK & 301 HTTPS redirect")

    # 2. Failing control: TLS 1.2 downgrade refused
    ctx12 = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx12.load_verify_locations(cafile=cert_pem)
    ctx12.maximum_version = ssl.TLSVersion.TLSv1_2
    c12 = TcpConn(wire, gmac, sport, dport=443); sport += 1
    c12.connect()
    t12 = TlsClient(c12, ctx12)
    refused = False
    try:
        t12.handshake(timeout=6.0)
    except Exception:
        refused = True
    t12.close()
    assert refused, "TLS 1.2 handshake unexpectedly succeeded!"
    say("PASS 2: TLS 1.2 client downgrade refused")

    # 3. TLS 1.3 static GET /
    st, _, body = tls_req(wire, gmac, sport, ctx13, b"GET / HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n"); sport += 1
    assert st == 200 and body == b"<h1>AfriHost OK</h1>\n", (st, body)
    say("PASS 3: :443 TLS 1.3 GET / -> 200 OK")

    # 4. Security negative matrix + anonymous/insufficient-right/expired/forged tokens
    expired_tok = sign_share_token(drive_key, b"docs", b"hello.bin", RIGHT_READ, 1700000000)
    forged_tok = sign_share_token(bytes([0x11] * 32), b"docs", b"hello.bin", RIGHT_READ, 1950000000)
    ro_tok = sign_share_token(drive_key, b"docs", b"hello.bin", RIGHT_READ, 1950000000)
    write_only_tok = sign_share_token(drive_key, b"docs", b"fill.bin", RIGHT_WRITE, 1950000000)
    read_only_bucket_tok = sign_share_token(drive_key, b"docs", b"", RIGHT_READ, 1950000000)
    neg = [
        ("anon_get", b"GET /drive/docs/hello.bin HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n", 403),
        ("anon_put", b"PUT /drive/docs/hello.bin HTTP/1.1\r\nHost: afrisovera.local\r\nContent-Length: 4\r\nConnection: close\r\n\r\ntest", 403),
        ("anon_del", b"DELETE /drive/docs/fill.bin HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n", 403),
        ("anon_prop", b"PROPFIND /drive/docs/ HTTP/1.1\r\nHost: afrisovera.local\r\nDepth: 1\r\nConnection: close\r\n\r\n", 403),
        ("write_no_del", ("DELETE /drive/docs/fill.bin?token=%s HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n" % write_only_tok).encode(), 403),
        ("read_no_list", ("PROPFIND /drive/docs/?token=%s HTTP/1.1\r\nHost: afrisovera.local\r\nDepth: 1\r\nConnection: close\r\n\r\n" % read_only_bucket_tok).encode(), 403),
        ("trav", b"PUT /drive/docs/../../system/evil HTTP/1.1\r\nHost: afrisovera.local\r\nContent-Length: 4\r\nConnection: close\r\n\r\ntest", 403),
        ("pct2e", b"GET /drive/docs/%2e%2e/secret HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n", 403),
        ("dot", b"GET /drive/docs/.hidden HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n", 403),
        ("expired", ("GET /drive/docs/hello.bin?token=%s HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n" % expired_tok).encode(), 403),
        ("forged", ("GET /drive/docs/hello.bin?token=%s HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n" % forged_tok).encode(), 403),
        ("ro_put", ("PUT /drive/docs/hello.bin?token=%s HTTP/1.1\r\nHost: afrisovera.local\r\nContent-Length: 4\r\nConnection: close\r\n\r\nabcd" % ro_tok).encode(), 403),
        ("prop_413", ("PROPFIND /drive/docs/?token=%s HTTP/1.1\r\nHost: afrisovera.local\r\nDepth: 1\r\nContent-Length: 5000\r\nConnection: close\r\n\r\n" % owner_tok).encode(), 413),
    ]
    for label, req, want in neg:
        st, _, _ = tls_req(wire, gmac, sport, ctx13, req); sport += 1
        assert st == want, "%s got %d expected %d" % (label, st, want)
    say("PASS 4: anonymous, wrong-right, traversal, dotfile, expired/forged tokens refused 403 & prop_413 refused 413")

    # 5. < 25% free-space floor -> 507 Insufficient Storage, then DELETE fill.bin
    over_hdr = ("PUT /drive/docs/overfloor.bin?token=%s HTTP/1.1\r\nHost: afrisovera.local\r\nContent-Length: 204800\r\nConnection: close\r\n\r\n" % owner_tok).encode()
    st, _, _ = tls_req(wire, gmac, sport, ctx13, over_hdr + b"Z" * 204800, timeout=25.0); sport += 1
    assert st == 507, "expected 507 for <25%% free-space floor, got %d" % st
    st, _, _ = tls_req(wire, gmac, sport, ctx13, ("DELETE /drive/docs/fill.bin?token=%s HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n" % owner_tok).encode()); sport += 1
    assert st == 204, "DELETE fill.bin failed: %d" % st
    say("PASS 5: <25%% free-space floor -> 507 & DELETE reclaimed filler")

    # 6. 256 KiB multi-chunk PUT -> keep-alive XML PROPFIND 207 + HEAD -> GET 200 -> share-token GET 200
    payload = make_payload_256k()
    put_hdr = ("PUT /drive/docs/hello.bin?token=%s HTTP/1.1\r\nHost: afrisovera.local\r\nContent-Length: %d\r\nConnection: close\r\n\r\n" % (owner_tok, len(payload))).encode()
    st, _, _ = tls_req(wire, gmac, sport, ctx13, put_hdr + payload, timeout=45.0); sport += 1
    assert st == 201, "256 KiB PUT got %d" % st

    c_ka = TcpConn(wire, gmac, sport, dport=443); sport += 1
    c_ka.connect()
    t_ka = TlsClient(c_ka, ctx13)
    t_ka.handshake()
    assert t_ka.ssl.version() == "TLSv1.3", "expected TLSv1.3 got %r" % (t_ka.ssl.version(),)
    prop_body = b'<?xml version="1.0"?><D:propfind xmlns:D="DAV:"><D:allprop/></D:propfind>'
    prop_hdr = (
        "PROPFIND /drive/docs/?token=%s HTTP/1.1\r\nHost: afrisovera.local\r\nDepth: 1\r\nContent-Type: application/xml\r\nContent-Length: %d\r\n\r\n"
        % (owner_tok, len(prop_body))
    ).encode()
    t_ka.send_all(prop_hdr)
    time.sleep(0.05)
    t_ka.send_all(prop_body)
    st, _, xml_b = t_ka.recv_http(timeout=25.0)
    assert st == 207, "PROPFIND got %d" % st
    root = ET.fromstring(xml_b.decode("utf-8"))
    ns = {"D": "DAV:"}
    hrefs = [el.text for el in root.findall(".//D:href", ns)]
    assert any(h and h.endswith("/drive/docs/hello.bin") for h in hrefs), "PROPFIND missing hello.bin: %r" % (hrefs,)
    lens = [el.text for el in root.findall(".//D:getcontentlength", ns)]
    assert "262144" in lens, "PROPFIND missing 262144 size: %r" % (lens,)
    t_ka.send_all(("HEAD /drive/docs/hello.bin?token=%s HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n" % owner_tok).encode())
    st_ka, hdrs_ka, _ = t_ka.recv_http(is_head=True, timeout=25.0)
    assert st_ka == 200 and hdrs_ka.get("content-length") == "262144", "keep-alive HEAD after PROPFIND failed: %d %r" % (st_ka, hdrs_ka)
    t_ka.close()

    st, _, got = tls_req(wire, gmac, sport, ctx13, ("GET /drive/docs/hello.bin?token=%s HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n" % owner_tok).encode(), timeout=35.0); sport += 1
    assert st == 200 and got == payload, "GET mismatch st=%d len=%d" % (st, len(got))

    good_tok = sign_share_token(drive_key, b"docs", b"hello.bin", RIGHT_READ, 1950000000)
    st, _, got2 = tls_req(wire, gmac, sport, ctx13, ("GET /drive/docs/hello.bin?token=%s HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n" % good_tok).encode(), timeout=35.0); sport += 1
    assert st == 200 and got2 == payload, "share-token GET mismatch st=%d len=%d" % (st, len(got2))
    say("PASS 6: 256 KiB TLS 1.3 PUT, keep-alive XML PROPFIND 207 + HEAD, GET, & share-token GET byte-equal")


def run_persist(wire, gmac, cert_pem, drive_key):
    ctx13 = tls_ctx_v13(cert_pem)
    owner_tok = sign_share_token(drive_key, b"docs", b"", ALL_RIGHTS, 1950000000)
    payload = make_payload_256k()
    st, _, got = tls_req(wire, gmac, 54000, ctx13, ("GET /drive/docs/hello.bin?token=%s HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n" % owner_tok).encode(), timeout=35.0)
    assert st == 200 and got == payload, "cold reboot GET mismatch st=%d len=%d" % (st, len(got))
    say("PASS persist: 256 KiB /drive/docs/hello.bin survived cold reboot")


def run_unsetclock(wire, gmac, cert_pem):
    ctx13 = tls_ctx_v13(cert_pem)
    c = TcpConn(wire, gmac, 54100, dport=443)
    c.connect()
    t = TlsClient(c, ctx13)
    refused = False
    try:
        t.handshake(timeout=6.0)
    except Exception:
        refused = True
    t.close()
    assert refused, "TLS handshake succeeded while CMOS clock was unset!"
    say("PASS unsetclock: TLS 1.3 refused while clock unset")


def run_trial(wire, gmac, cert_pem, drive_key):
    ctx13 = tls_ctx_v13(cert_pem)
    owner_tok = sign_share_token(drive_key, b"docs", b"", ALL_RIGHTS, 1950000000)
    st_anon, _, _ = tls_req(wire, gmac, 54199, ctx13, b"GET /drive/docs/hello.bin HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n")
    assert st_anon == 403, "trial anon GET expected 403, got %d" % st_anon
    st, _, _ = tls_req(wire, gmac, 54200, ctx13, ("PUT /drive/docs/trial.bin?token=%s HTTP/1.1\r\nHost: afrisovera.local\r\nContent-Length: 4\r\nConnection: close\r\n\r\ntest" % owner_tok).encode())
    assert st == 403, "trial PUT expected 403, got %d" % st
    st, _, _ = tls_req(wire, gmac, 54201, ctx13, ("DELETE /drive/docs/hello.bin?token=%s HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n" % owner_tok).encode())
    assert st == 403, "trial DELETE expected 403, got %d" % st
    st, _, got = tls_req(wire, gmac, 54202, ctx13, ("GET /drive/docs/hello.bin?token=%s HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n" % owner_tok).encode(), timeout=35.0)
    assert st == 200 and len(got) == 262144, "trial GET expected 200 & 262144, got %d %d" % (st, len(got))
    say("PASS trial: read-only trial refused PUT/DELETE 403 while serving authenticated GET")


def run_unmounted(wire, gmac):
    st, _, _ = plain_http_req(wire, gmac, 54300, 80, b"GET / HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n")
    assert st == 404, "unmounted GET / without test-grants expected 404, got %d" % st
    st2, _, _ = plain_http_req(wire, gmac, 54301, 80, b"GET /.well-known/acme-challenge/valid-token_0123456789abcdef HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n")
    assert st2 == 404, "unmounted ACME without test-grants expected 404, got %d" % st2
    say("PASS unmounted: fallback_scope_bytes refused (404) without test-grants")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--selftest", action="store_true")
    ap.add_argument("--mode", choices=["main", "persist", "unsetclock", "trial", "unmounted"])
    ap.add_argument("args", nargs="*")
    ns = ap.parse_args()
    if ns.selftest:
        run_selftest()
        return 0
    if not ns.mode or len(ns.args) < 4:
        print("usage: afrihost-sc8b-peer.py --mode <m> <portfile> <gofile> <donefile> <failfile> [cert_pem drive_key_hex]", file=sys.stderr)
        return 2

    portfile, gofile, donefile, failfile = ns.args[:4]
    srv = socket.create_server(("127.0.0.1", 0))
    srv.settimeout(60.0)
    with open(portfile, "w") as f:
        f.write(str(srv.getsockname()[1]))
    say("listening wire port %d mode=%s" % (srv.getsockname()[1], ns.mode))
    conn_sock, _ = srv.accept()
    srv.close()
    wire = Wire(conn_sock)
    try:
        gmac = bootstrap_wire(wire, gofile)
        if ns.mode == "main":
            cert_pem, dk_hex = ns.args[4], ns.args[5]
            run_main(wire, gmac, cert_pem, bytes.fromhex(dk_hex))
        elif ns.mode == "persist":
            run_persist(wire, gmac, ns.args[4], bytes.fromhex(ns.args[5]))
        elif ns.mode == "unsetclock":
            run_unsetclock(wire, gmac, ns.args[4])
        elif ns.mode == "trial":
            run_trial(wire, gmac, ns.args[4], bytes.fromhex(ns.args[5]))
        elif ns.mode == "unmounted":
            run_unmounted(wire, gmac)
        with open(donefile, "w") as f:
            f.write("PASS\n")
        say("PEER PASS (%s)" % ns.mode)
        return 0
    except Exception as exc:
        say("PEER FAIL (%s): %r" % (ns.mode, exc))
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
