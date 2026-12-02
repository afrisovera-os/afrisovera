#!/usr/bin/env python3
"""Deterministic Ethernet/TCP/TLS1.3 + Noise KK peer/bridge over QEMU -netdev socket
for scripts/pc-webmail-aicluster-test.sh (Wave 15C Slice W15-3: /webmail & SC-5 AI Cluster).

Modes:
  --selftest
  --mode webmail <portfile> <gofile> <donefile> <failfile> <cert_pem> <user> <password>
  --mode badcert <portfile> <gofile> <donefile> <failfile> <cert_pem> <user> <password>
  --mode dual    <portfileA> <portfileB> <readyfile> <stopfile>
  --mode ai-neg  <portfile> <gofile> <donefile> <failfile> <node_b_pk_hex> <node_a_sk_hex> <model_sha_hex> <submode>
"""
import argparse
import hashlib
import hmac
import re
import select
import socket
import ssl
import struct
import sys
import time
import os
import urllib.parse
from cryptography.hazmat.primitives import serialization as ser
from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey, X25519PublicKey
from cryptography.hazmat.primitives.ciphers.aead import ChaCha20Poly1305

PEER_MAC = bytes([0x52, 0x55, 0x0A, 0x00, 0x02, 0x02])
ROUTER_MAC = bytes([0x52, 0x55, 0xC0, 0xA8, 0x32, 0x01])
PEER_IP = bytes([10, 0, 2, 2])
DNS_IP = bytes([10, 0, 2, 3])
NODE_A_IP = bytes([10, 0, 2, 15])
SNAT_B_IP = bytes([10, 0, 2, 250])
NODE_B_LAN_IP = bytes([192, 168, 50, 10])
LAN_B_GW_IP = bytes([192, 168, 50, 1])
RAW = (ser.Encoding.Raw, ser.PublicFormat.Raw)
T0 = time.time()

EXPECTED_CSP = "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'"

REC_AI_JOB_REQ = 0x30
REC_AI_JOB_RESP = 0x31
REC_AI_JOB_ERR = 0x32
REC_AI_STATUS_REQ = 0x33
REC_AI_STATUS_RESP = 0x34

ERR_DIGEST_UNTRUSTED = 1
ERR_BUDGET_EXCEEDED = 2
ERR_MODEL_MISSING = 3
ERR_WORKER_DISABLED = 4
ERR_TIMEOUT = 5
ERR_MALFORMED = 6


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


def hm(k, m):
    return hmac.new(k, m, hashlib.sha256).digest()


def hkdf2(ck, ikm):
    temp = hm(ck, ikm)
    o1 = hm(temp, b"\x01")
    o2 = hm(temp, o1 + b"\x02")
    return o1, o2


def nonce12(n):
    return b"\x00\x00\x00\x00" + struct.pack("<Q", n)


def sha256(parts):
    h = hashlib.sha256()
    for p in parts:
        h.update(p)
    return h.digest()


def ai_cluster_prologue():
    p = b"AFRISOVERA-AI-CLUSTER-V1\x00\x01"
    assert len(p) == 26
    return p


class NoiseKK:
    NAME = b"Noise_KK_25519_ChaChaPoly_SHA256"

    def __init__(self, s_priv, e_priv, rs_pub, initiator, prologue):
        self.h = self.NAME
        self.ck = self.NAME
        self.k = None
        self.n = 0
        self.s_priv = s_priv
        self.s_pub = s_priv.public_key().public_bytes(*RAW)
        self.e_priv = e_priv
        self.e_pub = e_priv.public_key().public_bytes(*RAW)
        self.rs = rs_pub
        self.re = None
        self.initiator = initiator
        self.mix_hash(prologue)
        if initiator:
            self.mix_hash(self.s_pub)
            self.mix_hash(self.rs)
        else:
            self.mix_hash(self.rs)
            self.mix_hash(self.s_pub)

    def mix_hash(self, data):
        self.h = sha256([self.h, data])

    def mix_key(self, ikm):
        self.ck, self.k = hkdf2(self.ck, ikm)
        self.n = 0

    def dh(self, priv, pub_bytes):
        ss = priv.exchange(X25519PublicKey.from_public_bytes(pub_bytes))
        assert ss != b"\x00" * 32
        return ss

    def encrypt_and_hash(self, pt):
        ct = pt if self.k is None else ChaCha20Poly1305(self.k).encrypt(nonce12(self.n), pt, self.h)
        if self.k is not None:
            self.n += 1
        self.mix_hash(ct)
        return ct

    def decrypt_and_hash(self, ct):
        pt = ct if self.k is None else ChaCha20Poly1305(self.k).decrypt(nonce12(self.n), ct, self.h)
        if self.k is not None:
            self.n += 1
        self.mix_hash(ct)
        return pt

    def write_m1(self, payload=b""):
        out = bytearray(self.e_pub)
        self.mix_hash(self.e_pub)
        self.mix_key(self.dh(self.e_priv, self.rs))
        self.mix_key(self.dh(self.s_priv, self.rs))
        out.extend(self.encrypt_and_hash(payload))
        return bytes(out)

    def read_m2(self, msg):
        self.re = msg[:32]
        self.mix_hash(self.re)
        self.mix_key(self.dh(self.e_priv, self.re))
        self.mix_key(self.dh(self.s_priv, self.re))
        return self.decrypt_and_hash(msg[32:])

    def split(self):
        k1, k2 = hkdf2(self.ck, b"")
        return (k1, k2) if self.initiator else (k2, k1)


def seal_frame(tx_key, tx_n, pt):
    ct = ChaCha20Poly1305(tx_key).encrypt(nonce12(tx_n), pt, b"")
    return struct.pack("<H", len(ct)) + ct, tx_n + 1


def open_frame(rx_key, rx_n, ct):
    pt = ChaCha20Poly1305(rx_key).decrypt(nonce12(rx_n), ct, b"")
    return pt, rx_n + 1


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


class QemuWire:
    def __init__(self, sock):
        self.s = sock
        self.s.setblocking(False)
        self.buf = bytearray()

    def pop_frames(self):
        try:
            while True:
                chunk = self.s.recv(65536)
                if not chunk:
                    return None
                self.buf.extend(chunk)
        except BlockingIOError:
            pass
        out = []
        while len(self.buf) >= 4:
            n = struct.unpack(">I", self.buf[:4])[0]
            if len(self.buf) < 4 + n:
                break
            out.append(bytes(self.buf[4:4 + n]))
            del self.buf[:4 + n]
        return out

    def send_frame(self, fr):
        pkt = struct.pack(">I", len(fr)) + fr
        self.s.setblocking(True)
        try:
            self.s.sendall(pkt)
        finally:
            self.s.setblocking(False)


def build_arp_reply(src_mac, src_ip, dst_mac, dst_ip):
    return (
        dst_mac + src_mac + b"\x08\x06"
        + struct.pack(">HHBBH", 1, 0x0800, 6, 4, 2)
        + src_mac + src_ip + dst_mac + dst_ip
    )


def build_udp_frame(src_mac, dst_mac, sport, dport, payload, src_ip, dst_ip):
    ulen = 8 + len(payload)
    udp = struct.pack(">HHHH", sport, dport, ulen, 0) + payload
    pseudo = src_ip + dst_ip + bytes([0, 17]) + struct.pack(">H", ulen)
    ck = csum(pseudo + udp) or 0xFFFF
    udp = udp[:6] + struct.pack(">H", ck) + udp[8:]
    total = 20 + ulen
    ip = struct.pack(">BBHHHBBH", 0x45, 0, total, 0x1122, 0, 64, 17, 0) + src_ip + dst_ip
    ip = ip[:10] + struct.pack(">H", csum(ip)) + ip[12:]
    return dst_mac + src_mac + b"\x08\x00" + ip + udp


def build_tcp_frame(dst_mac, sport, dport, seq, ack, flags, payload=b"", src_ip=PEER_IP, dst_ip=NODE_A_IP, src_mac=PEER_MAC):
    tcp = struct.pack(">HHIIBBHHH", sport, dport, seq & 0xFFFFFFFF, ack & 0xFFFFFFFF, 0x50, flags, 0xFFFF, 0, 0) + payload
    pseudo = src_ip + dst_ip + bytes([0, 6]) + struct.pack(">H", len(tcp))
    ck = csum(pseudo + tcp)
    tcp = tcp[:16] + struct.pack(">H", ck) + tcp[18:]
    total = 20 + len(tcp)
    ip = struct.pack(">BBHHHBBH", 0x45, 0, total, 0x3344, 0, 64, 6, 0) + src_ip + dst_ip
    ip = ip[:10] + struct.pack(">H", csum(ip)) + ip[12:]
    return dst_mac + src_mac + b"\x08\x00" + ip + tcp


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
    return fr[26:30], fr[30:34], sport, dport, seq, ack, flags, win, fr[t + hlen:14 + total]


def maybe_answer_dhcp_arp(wire, fr, mac_box, our_mac, our_ip, assign_ip, subnet_mask, gw_ip, dns_ip, extra_arps=()):
    if len(fr) < 14:
        return False
    if mac_box[0] is None and fr[6:12] != our_mac:
        mac_box[0] = fr[6:12]
    if fr[12:14] == b"\x08\x06" and len(fr) >= 42:
        op = (fr[20] << 8) | fr[21]
        if op == 1:
            sha = fr[22:28]
            tpa = fr[38:42]
            mac_box[0] = sha
            if tpa in (our_ip, gw_ip) or tpa in extra_arps:
                wire.send_frame(build_arp_reply(our_mac, tpa, sha, fr[28:32]))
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
                mac_box[0] = chaddr
                bootp = bytearray(240)
                bootp[0] = 2
                bootp[1] = 1
                bootp[2] = 6
                bootp[4:8] = payload[4:8]
                bootp[16:20] = assign_ip
                bootp[20:24] = gw_ip
                bootp[28:34] = chaddr
                bootp[236:240] = b"\x63\x82\x53\x63"
                opts = (
                    bytes([53, 1, reply_type, 54, 4]) + gw_ip
                    + bytes([51, 4, 0, 1, 81, 128, 1, 4]) + subnet_mask
                    + bytes([3, 4]) + gw_ip
                    + bytes([6, 4]) + dns_ip + bytes([255])
                )
                wire.send_frame(build_udp_frame(our_mac, chaddr, 67, 68, bytes(bootp) + opts, src_ip=gw_ip, dst_ip=assign_ip))
                return True
    return False


def maybe_answer_single_boot(wire, fr, guest_mac_box):
    return maybe_answer_dhcp_arp(
        wire, fr, guest_mac_box,
        PEER_MAC, PEER_IP, NODE_A_IP, bytes([255, 255, 255, 0]), PEER_IP, DNS_IP,
    )


class TcpConn:
    def __init__(self, wire, guest_mac, sport, dport=443):
        self.wire = wire
        self.guest_mac = guest_mac
        self.sport = sport
        self.dport = dport
        self.seq = 0x4100_0000 + (sport & 0xFFFF)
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
            if maybe_answer_single_boot(self.wire, fr, [self.guest_mac]):
                continue
            t = parse_tcp(fr)
            if t and t[2] == self.dport and t[3] == self.sport:
                _, _, _, _, gseq, gack, flags, win, _ = t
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
        if not t or t[2] != self.dport or t[3] != self.sport:
            return False
        _, _, _, _, gseq, gack, flags, win, payload = t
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
        if maybe_answer_single_boot(self.wire, fr, [self.guest_mac]):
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
                        raise TimeoutError("TCP send window wait timeout")
                    if self.guest_win < len(chunk) and time.time() - last_probe >= 0.05:
                        self.wire.send_frame(build_tcp_frame(self.guest_mac, self.sport, self.dport, (self.seq - 1) & 0xFFFFFFFF, self.ack, 0x10, b"\x00"))
                        last_probe = time.time()
                    self.pump_once()
            self.wire.send_frame(build_tcp_frame(self.guest_mac, self.sport, self.dport, self.seq, self.ack, 0x18, chunk))
            self.seq = (self.seq + len(chunk)) & 0xFFFFFFFF
            off += len(chunk)
            while True:
                fr = self.wire.recv_frame()
                if not fr or fr is False:
                    break
                if not maybe_answer_single_boot(self.wire, fr, [self.guest_mac]):
                    self.feed(fr)
                if self.peer_rst or self.peer_fin:
                    return

    def recv_some(self, timeout=10.0):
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
            if maybe_answer_single_boot(self.wire, fr, [self.guest_mac]):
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

    def handshake(self, timeout=12.0):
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

    def recv_http(self, is_head=False, timeout=25.0):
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
                    raise EOFError("peer closed TLS before complete HTTP response")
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


def plain_http_req(wire, gmac, sport, port, req_bytes):
    c = TcpConn(wire, gmac, sport, dport=port)
    c.connect()
    c.send(req_bytes)
    buf = bytearray()
    deadline = time.time() + 10.0
    while time.time() < deadline:
        chunk = c.recv_some(timeout=max(0.2, deadline - time.time()))
        if not chunk:
            parsed = parse_http_one(buf)
            if parsed is not None:
                c.close()
                return parsed
            raise RuntimeError("plain HTTP closed early")
        buf.extend(chunk)
        parsed = parse_http_one(buf)
        if parsed is not None:
            c.close()
            return parsed
    raise TimeoutError("plain HTTP timeout")


def tls_ctx_v13(cert_pem):
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.load_verify_locations(cafile=cert_pem)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.maximum_version = ssl.TLSVersion.TLSv1_3
    ctx.check_hostname = True
    return ctx


def tls_req(wire, gmac, sport, ctx, req_bytes, is_head=False, timeout=30.0):
    c = TcpConn(wire, gmac, sport, dport=443)
    c.connect()
    t = TlsClient(c, ctx)
    t.handshake()
    assert t.ssl.version() == "TLSv1.3", "expected TLSv1.3 got %r" % (t.ssl.version(),)
    t.send_all(req_bytes)
    st, hdrs, body = t.recv_http(is_head=is_head, timeout=timeout)
    t.close()
    return st, hdrs, body


def verify_webmail_headers_and_html(hdrs, body):
    csp = hdrs.get("content-security-policy", "")
    assert csp == EXPECTED_CSP, f"unexpected CSP: {csp!r}"
    assert hdrs.get("x-content-type-options") == "nosniff", f"missing nosniff: {hdrs!r}"
    assert hdrs.get("cache-control") == "no-store", f"missing no-store: {hdrs!r}"
    assert hdrs.get("referrer-policy") == "no-referrer", f"missing no-referrer: {hdrs!r}"
    assert hdrs.get("x-frame-options") == "DENY", f"missing DENY: {hdrs!r}"
    low = body.lower()
    assert b"<script" not in low, f"raw <script found in HTML: {body[:400]!r}"


def verify_cookie_attrs(set_cookie):
    parts = [p.strip() for p in set_cookie.split(";")]
    assert parts[0].startswith("afri_wm="), f"bad cookie name: {set_cookie!r}"
    val = parts[0].split("=", 1)[1]
    assert "." in val and len(val) == 97, f"bad cookie token format: {val!r}"
    attrs = set(parts[1:])
    for req in ("HttpOnly", "Secure", "SameSite=Strict", "Path=/webmail", "Max-Age=900"):
        assert req in attrs, f"missing cookie attr {req!r} in {set_cookie!r}"
    return parts[0]


def encode_ai_job_req(job_id, model_sha, max_tokens, timeout_ms, prompt_bytes):
    return (
        struct.pack("<BQ", REC_AI_JOB_REQ, job_id)
        + model_sha
        + struct.pack("<HIH", max_tokens, timeout_ms, len(prompt_bytes))
        + prompt_bytes
    )


def decode_ai_resp(pt):
    tag = pt[0]
    if tag == REC_AI_JOB_RESP:
        assert len(pt) >= 49
        job_id = struct.unpack("<Q", pt[1:9])[0]
        msha = pt[9:41]
        toks, elapsed, olen = struct.unpack("<HIH", pt[41:49])
        assert len(pt) == 49 + olen
        return ("resp", job_id, msha, toks, elapsed, pt[49:])
    if tag == REC_AI_JOB_ERR:
        assert len(pt) == 10
        job_id, code = struct.unpack("<QB", pt[1:10])
        return ("err", job_id, code)
    if tag == REC_AI_STATUS_RESP:
        assert len(pt) == 6
        return ("status", pt[1], pt[2], struct.unpack("<H", pt[3:5])[0], pt[5])
    raise AssertionError(f"unexpected tag {tag:#x}")


def bootstrap_single_wire(wire, gofile):
    guest_mac = [None]
    wait_start = time.time()
    while not os.path.exists(gofile):
        if time.time() - wait_start > 120.0:
            raise TimeoutError("timed out waiting for gofile")
        fr = wire.recv_frame()
        if fr is False:
            raise RuntimeError("wire closed before gofile")
        if fr is not None:
            maybe_answer_single_boot(wire, fr, guest_mac)
    if guest_mac[0] is None:
        arp_req = (
            b"\xff\xff\xff\xff\xff\xff" + PEER_MAC + b"\x08\x06"
            + struct.pack(">HHBBH", 1, 0x0800, 6, 4, 1)
            + PEER_MAC + PEER_IP + b"\x00\x00\x00\x00\x00\x00" + NODE_A_IP
        )
        wire.send_frame(arp_req)
        for _ in range(100):
            fr = wire.recv_frame()
            if fr is not None and fr is not False:
                maybe_answer_single_boot(wire, fr, guest_mac)
                if guest_mac[0] is not None:
                    break
    assert guest_mac[0] is not None, "never learned guest MAC"
    return guest_mac[0]


def build_https_post(path, form_dict, cookie=None):
    body = urllib.parse.urlencode(form_dict).encode("ascii")
    hdrs = [
        f"POST {path} HTTP/1.1",
        "Host: afrisovera.local",
        "Content-Type: application/x-www-form-urlencoded",
        f"Content-Length: {len(body)}",
    ]
    if cookie:
        hdrs.append(f"Cookie: {cookie}")
    hdrs.append("Connection: close")
    return ("\r\n".join(hdrs) + "\r\n\r\n").encode("ascii") + body


def build_https_get(path, cookie=None):
    hdrs = [
        f"GET {path} HTTP/1.1",
        "Host: afrisovera.local",
    ]
    if cookie:
        hdrs.append(f"Cookie: {cookie}")
    hdrs.append("Connection: close")
    return ("\r\n".join(hdrs) + "\r\n\r\n").encode("ascii")


def run_webmail(wire, gmac, cert_pem, user, password):
    ctx13 = tls_ctx_v13(cert_pem)
    sport = 55000

    # 1. Port 80 cleartext -> 308 Permanent Redirect to https:// without accepting credentials
    st, hdrs, _ = plain_http_req(
        wire, gmac, sport, 80,
        b"GET /webmail HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n",
    ); sport += 1
    assert st == 308 and hdrs.get("location") == "https://afrisovera.local/webmail", (st, hdrs)
    st, hdrs, _ = plain_http_req(
        wire, gmac, sport, 80,
        build_https_post("/webmail/login", {"user": user, "pass": password}),
    ); sport += 1
    assert st == 308 and "set-cookie" not in hdrs, (st, hdrs)
    say("PASS 1: :80 GET & POST /webmail -> 308 HTTPS redirect with 0 cookie/auth")

    # 2. Unauthenticated :443 /webmail/inbox -> 401 with strict CSP; disallowed POST / -> 405
    st, hdrs, body = tls_req(wire, gmac, sport, ctx13, build_https_get("/webmail/inbox")); sport += 1
    assert st == 401, (st, body)
    verify_webmail_headers_and_html(hdrs, body)
    st, _, _ = tls_req(
        wire, gmac, sport, ctx13,
        b"POST / HTTP/1.1\r\nHost: afrisovera.local\r\nContent-Length: 4\r\nConnection: close\r\n\r\ntest",
    ); sport += 1
    assert st == 405, f"expected 405 for POST /, got {st}"
    st, _, _ = tls_req(
        wire, gmac, sport, ctx13,
        b"POST /webmail/inbox HTTP/1.1\r\nHost: afrisovera.local\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    ); sport += 1
    assert st == 405, f"expected 405 for POST /webmail/inbox, got {st}"
    say("PASS 2: unauthenticated 401 + strict CSP + 405 disallowed POST routes")

    # 3. GET /webmail -> 200 login form; wrong password -> 401
    st, hdrs, body = tls_req(wire, gmac, sport, ctx13, build_https_get("/webmail")); sport += 1
    assert st == 200 and b"/webmail/login" in body, (st, body)
    verify_webmail_headers_and_html(hdrs, body)
    st, hdrs, _ = tls_req(
        wire, gmac, sport, ctx13,
        build_https_post("/webmail/login", {"user": user, "pass": "wrong-pw"}),
    ); sport += 1
    assert st == 401 and "set-cookie" not in hdrs, (st, hdrs)

    # 4. Valid login -> 303 + HttpOnly Secure SameSite=Strict Path=/webmail Max-Age=900 cookie
    st, hdrs, _ = tls_req(
        wire, gmac, sport, ctx13,
        build_https_post("/webmail/login", {"user": user, "pass": password}),
    ); sport += 1
    assert st == 303 and hdrs.get("location") == "/webmail/inbox", (st, hdrs)
    cookie_kv = verify_cookie_attrs(hdrs.get("set-cookie", ""))
    say("PASS 3: login + exact Set-Cookie security attributes verified")

    # 5. Fetch inbox + extract CSRF; verify missing/tampered CSRF rejected 403 & CRLF injection rejected 400
    st, hdrs, body = tls_req(wire, gmac, sport, ctx13, build_https_get("/webmail/inbox", cookie=cookie_kv)); sport += 1
    assert st == 200, (st, body)
    verify_webmail_headers_and_html(hdrs, body)
    m = re.search(rb'name="csrf" value="([0-9a-f]{64})"', body)
    assert m, f"missing 64-hex CSRF input in inbox HTML: {body!r}"
    csrf = m.group(1).decode("ascii")

    st, _, _ = tls_req(
        wire, gmac, sport, ctx13,
        build_https_post("/webmail/send", {"to": user, "subject": "hi", "body": "x"}, cookie=cookie_kv),
    ); sport += 1
    assert st == 403, f"expected 403 without CSRF, got {st}"
    bad_csrf = ("0" if csrf[0] != "0" else "1") + csrf[1:]
    st, _, _ = tls_req(
        wire, gmac, sport, ctx13,
        build_https_post("/webmail/send", {"csrf": bad_csrf, "to": user, "subject": "hi", "body": "x"}, cookie=cookie_kv),
    ); sport += 1
    assert st == 403, f"expected 403 tampered CSRF, got {st}"
    st, _, _ = tls_req(
        wire, gmac, sport, ctx13,
        build_https_post("/webmail/send", {"csrf": csrf, "to": user, "subject": "bad\r\nBcc: evil@local.test", "body": "ok"}, cookie=cookie_kv),
    ); sport += 1
    assert st == 400, f"expected 400 CRLF subject injection, got {st}"
    st, _, _ = tls_req(
        wire, gmac, sport, ctx13,
        build_https_post("/webmail/send", {"csrf": csrf, "to": user + "\r\n", "subject": "ok", "body": "ok"}, cookie=cookie_kv),
    ); sport += 1
    assert st == 400, f"expected 400 CRLF recipient injection, got {st}"
    say("PASS 4: CSRF constant-time 403 + SMTP CR/LF header injection 400")

    # 6. Send email containing XSS payload via SMTPS loopback -> verify HTML-escaped inbox + msg view
    xss_subj = 'XSS <script>alert(1)</script> & "q" \'s\''
    xss_body = 'Body <script>evil()</script> & \'single\' "double"'
    st, hdrs, _ = tls_req(
        wire, gmac, sport, ctx13,
        build_https_post("/webmail/send", {"csrf": csrf, "to": user, "subject": xss_subj, "body": xss_body}, cookie=cookie_kv),
    ); sport += 1
    assert st == 303 and hdrs.get("location") == "/webmail/inbox", (st, hdrs)

    st, hdrs, body = tls_req(wire, gmac, sport, ctx13, build_https_get("/webmail/inbox", cookie=cookie_kv)); sport += 1
    assert st == 200, (st, body)
    verify_webmail_headers_and_html(hdrs, body)
    assert b"&lt;script&gt;alert(1)&lt;/script&gt; &amp; &quot;q&quot; &#39;s&#39;" in body, f"escaped subject missing in inbox: {body!r}"

    st, hdrs, body = tls_req(wire, gmac, sport, ctx13, build_https_get("/webmail/msg?id=1", cookie=cookie_kv)); sport += 1
    assert st == 200, (st, body)
    verify_webmail_headers_and_html(hdrs, body)
    assert b"&lt;script&gt;evil()&lt;/script&gt; &amp; &#39;single&#39; &quot;double&quot;" in body, f"escaped body missing in msg view: {body!r}"
    say("PASS 5: loopback SMTPS send + IMAPS read + HTML entity escaping (& < > \" ') + 0 <script>")

    # 7. Delete message via CSRF-checked POST -> verify 0 messages remain; then logout & verify old cookie fails 401
    st, hdrs, _ = tls_req(
        wire, gmac, sport, ctx13,
        build_https_post("/webmail/delete", {"csrf": csrf, "id": "1"}, cookie=cookie_kv),
    ); sport += 1
    assert st == 303 and hdrs.get("location") == "/webmail/inbox", (st, hdrs)
    st, hdrs, body = tls_req(wire, gmac, sport, ctx13, build_https_get("/webmail/inbox", cookie=cookie_kv)); sport += 1
    assert st == 200 and b"Messages (0)" in body, (st, body)

    st, hdrs, _ = tls_req(
        wire, gmac, sport, ctx13,
        build_https_post("/webmail/logout", {"csrf": csrf}, cookie=cookie_kv),
    ); sport += 1
    assert st == 303 and "Max-Age=0" in hdrs.get("set-cookie", ""), (st, hdrs)
    st, _, _ = tls_req(wire, gmac, sport, ctx13, build_https_get("/webmail/inbox", cookie=cookie_kv)); sport += 1
    assert st == 401, f"old cookie accepted after logout: {st}"
    say("PASS 6: DELETE/EXPUNGE + logout session wipe verified")


def run_badcert(wire, gmac, cert_pem, user, password):
    ctx13 = tls_ctx_v13(cert_pem)
    st, _, body = tls_req(
        wire, gmac, 55500, ctx13,
        build_https_post("/webmail/login", {"user": user, "pass": password}),
    )
    assert st == 502 and b"Loopback mail cert mismatch" in body, f"expected 502 BadCert mismatch, got {st} {body!r}"
    say("PASS badcert: mismatched loopback mail_cert.sha256 refused 502")


def rewrite_ipv4_tcp(fr, new_src_mac, new_dst_mac, new_src_ip, new_dst_ip):
    if len(fr) < 54 or fr[12:14] != b"\x08\x00" or fr[23] != 6:
        return None
    ihl = (fr[14] & 0x0F) * 4
    total = (fr[16] << 8) | fr[17]
    if total < ihl + 20 or len(fr) < 14 + total:
        return None
    b = bytearray(fr[:14 + total])
    b[0:6] = new_dst_mac
    b[6:12] = new_src_mac
    if new_src_ip is not None:
        b[26:30] = new_src_ip
    if new_dst_ip is not None:
        b[30:34] = new_dst_ip
    b[24:26] = b"\x00\x00"
    b[24:26] = struct.pack(">H", csum(bytes(b[14:14 + ihl])))
    t = 14 + ihl
    tlen = total - ihl
    b[t + 16:t + 18] = b"\x00\x00"
    pseudo = bytes(b[26:30]) + bytes(b[30:34]) + bytes([0, 6]) + struct.pack(">H", tlen)
    b[t + 16:t + 18] = struct.pack(">H", csum(pseudo + bytes(b[t:14 + total])))
    return bytes(b)


class Hub:
    def __init__(self, wire_a, wire_b=None):
        self.wire_a = wire_a
        self.wire_b = wire_b
        self.mac_a = [None]
        self.mac_b = [None]
        self.conns = {}

    def register_conn(self, c):
        self.conns[(c.sport, c.dport)] = c

    def unregister_conn(self, c):
        self.conns.pop((c.sport, c.dport), None)

    def pump_once(self, wait_s=0.005):
        socks = [self.wire_a.s] + ([self.wire_b.s] if self.wire_b else [])
        rlist, _, _ = select.select(socks, [], [], wait_s)
        for s in rlist:
            if s is self.wire_a.s:
                frames = self.wire_a.pop_frames()
                if frames is None:
                    raise RuntimeError("wire A closed")
                for fr in frames:
                    self._handle_a(fr)
            elif self.wire_b and s is self.wire_b.s:
                frames = self.wire_b.pop_frames()
                if frames is None:
                    raise RuntimeError("wire B closed")
                for fr in frames:
                    self._handle_b(fr)

    def _handle_a(self, fr):
        if maybe_answer_dhcp_arp(
            self.wire_a, fr, self.mac_a, PEER_MAC, PEER_IP, NODE_A_IP,
            bytes([255, 255, 255, 0]), PEER_IP, DNS_IP, extra_arps=(SNAT_B_IP,),
        ):
            return
        t = parse_tcp(fr)
        if not t:
            return
        _, dst_ip, sport, dport, seq, ack, flags, win, payload = t
        if self.wire_b and self.mac_b[0] and dst_ip == SNAT_B_IP:
            rw = rewrite_ipv4_tcp(fr, ROUTER_MAC, self.mac_b[0], None, NODE_B_LAN_IP)
            if rw:
                self.wire_b.send_frame(rw)
            return
        if dst_ip == PEER_IP:
            c = self.conns.get((dport, sport))
            if c:
                c.feed_tcp(seq, ack, flags, win, payload)

    def _handle_b(self, fr):
        if maybe_answer_dhcp_arp(
            self.wire_b, fr, self.mac_b, ROUTER_MAC, LAN_B_GW_IP, NODE_B_LAN_IP,
            bytes([255, 255, 255, 0]), LAN_B_GW_IP, LAN_B_GW_IP,
        ):
            return
        t = parse_tcp(fr)
        if not t:
            return
        src_ip, dst_ip, _, _, _, _, _, _, _ = t
        if src_ip == NODE_B_LAN_IP and dst_ip == NODE_A_IP and self.mac_a[0]:
            rw = rewrite_ipv4_tcp(fr, PEER_MAC, self.mac_a[0], SNAT_B_IP, None)
            if rw:
                self.wire_a.send_frame(rw)


class HubTcpConn:
    def __init__(self, hub, sport, dport):
        self.hub = hub
        self.sport = sport
        self.dport = dport
        self.seq = 0x5200_0000 + (sport & 0xFFFF)
        self.guest_ack = self.seq
        self.guest_win = 4096
        self.ack = 0
        self.syn_ack = False
        self.rx = bytearray()
        self.peer_fin = False
        self.peer_rst = False
        hub.register_conn(self)

    def connect(self, timeout=10.0):
        while not self.hub.mac_a[0]:
            self.hub.pump_once(0.01)
        gmac = self.hub.mac_a[0]
        self.hub.wire_a.send_frame(build_tcp_frame(gmac, self.sport, self.dport, self.seq, 0, 0x02))
        self.seq = (self.seq + 1) & 0xFFFFFFFF
        deadline = time.time() + timeout
        while time.time() < deadline:
            self.hub.pump_once(0.005)
            if self.peer_rst:
                raise RuntimeError("peer reset during connect")
            if self.syn_ack:
                self.hub.wire_a.send_frame(build_tcp_frame(gmac, self.sport, self.dport, self.seq, self.ack, 0x10))
                return
        raise TimeoutError("SYN/ACK timeout")

    def feed_tcp(self, gseq, gack, flags, win, payload):
        if flags & 0x04:
            self.peer_rst = True
            return
        if not self.syn_ack and (flags & 0x12) == 0x12 and gack == self.seq:
            self.syn_ack = True
            self.guest_ack = gack
            self.guest_win = win
            self.ack = (gseq + 1) & 0xFFFFFFFF
            return
        if gack != 0:
            self.guest_ack = gack
        self.guest_win = win
        if payload:
            if gseq == self.ack:
                self.rx.extend(payload)
                self.ack = (self.ack + len(payload)) & 0xFFFFFFFF
            self.hub.wire_a.send_frame(build_tcp_frame(self.hub.mac_a[0], self.sport, self.dport, self.seq, self.ack, 0x10))
        if (flags & 0x01) and not self.peer_fin:
            self.peer_fin = True
            self.ack = (self.ack + 1) & 0xFFFFFFFF
            self.hub.wire_a.send_frame(build_tcp_frame(self.hub.mac_a[0], self.sport, self.dport, self.seq, self.ack, 0x11))

    def send(self, data):
        gmac = self.hub.mac_a[0]
        off = 0
        while off < len(data):
            chunk = data[off:off + 1024]
            deadline = time.time() + 10.0
            while self.guest_win < len(chunk) or ((self.seq - self.guest_ack) & 0xFFFFFFFF) >= min(self.guest_win, 2048):
                if self.peer_rst or self.peer_fin:
                    return
                if time.time() >= deadline:
                    raise TimeoutError("TCP send window timeout")
                self.hub.pump_once(0.005)
            self.hub.wire_a.send_frame(build_tcp_frame(gmac, self.sport, self.dport, self.seq, self.ack, 0x18, chunk))
            self.seq = (self.seq + len(chunk)) & 0xFFFFFFFF
            off += len(chunk)
            self.hub.pump_once(0.001)

    def recv_some(self, timeout=10.0):
        deadline = time.time() + timeout
        while time.time() < deadline:
            if self.rx:
                out = bytes(self.rx)
                self.rx.clear()
                return out
            if self.peer_rst or self.peer_fin:
                return b""
            self.hub.pump_once(0.005)
        raise TimeoutError("TCP recv timeout")

    def recv_exact(self, n, buf, timeout=10.0):
        deadline = time.time() + timeout
        while len(buf) < n:
            left = deadline - time.time()
            if left <= 0:
                raise TimeoutError("recv_exact timeout")
            more = self.recv_some(timeout=left)
            if not more:
                raise EOFError("peer closed")
            buf.extend(more)
        out = bytes(buf[:n])
        del buf[:n]
        return out

    def close(self):
        if self.hub.mac_a[0] and not self.peer_fin and not self.peer_rst:
            self.hub.wire_a.send_frame(build_tcp_frame(self.hub.mac_a[0], self.sport, self.dport, self.seq, self.ack, 0x11))
            self.seq = (self.seq + 1) & 0xFFFFFFFF
        self.hub.unregister_conn(self)


def ai_noise_connect(hub, sport, init_priv, resp_pub):
    c = HubTcpConn(hub, sport, 51823)
    c.connect()
    buf = bytearray()
    eph = X25519PrivateKey.generate()
    hs = NoiseKK(init_priv, eph, resp_pub, True, ai_cluster_prologue())
    m1 = hs.write_m1()
    c.send(struct.pack("<H", len(m1)) + m1)
    m2_hdr = c.recv_exact(2, buf, timeout=8.0)
    m2_len = struct.unpack("<H", m2_hdr)[0]
    m2 = c.recv_exact(m2_len, buf, timeout=8.0)
    hs.read_m2(m2)
    tx_k, rx_k = hs.split()
    return c, buf, tx_k, rx_k


def send_nf(c, tx_k, tx_n, pt):
    pkt, tx_n = seal_frame(tx_k, tx_n, pt)
    c.send(pkt)
    return tx_n


def recv_nf(c, buf, rx_k, rx_n):
    hdr = c.recv_exact(2, buf, timeout=10.0)
    clen = struct.unpack("<H", hdr)[0]
    ct = c.recv_exact(clen, buf, timeout=10.0)
    pt, rx_n = open_frame(rx_k, rx_n, ct)
    return decode_ai_resp(pt), rx_n


def run_dual(portfile_a, portfile_b, readyfile, stopfile):
    srv_a = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv_a.bind(("127.0.0.1", 0))
    srv_a.listen(1)
    srv_b = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv_b.bind(("127.0.0.1", 0))
    srv_b.listen(1)
    open(portfile_a, "w").write(f"{srv_a.getsockname()[1]}\n")
    open(portfile_b, "w").write(f"{srv_b.getsockname()[1]}\n")
    srv_a.settimeout(90.0)
    srv_b.settimeout(90.0)
    ca, _ = srv_a.accept()
    cb, _ = srv_b.accept()
    srv_a.close()
    srv_b.close()
    hub = Hub(QemuWire(ca), QemuWire(cb))
    open(readyfile, "w").write("1\n")
    say("dual AI cluster bridge ready")
    macs_written = False
    while not os.path.exists(stopfile):
        try:
            hub.pump_once(0.01)
            if not macs_written and hub.mac_a[0] is not None and hub.mac_b[0] is not None:
                open(f"{readyfile}.macs", "w").write("1\n")
                macs_written = True
        except RuntimeError:
            break
    say("dual AI cluster bridge stopping")
    return 0


def run_ai_neg(portfile, gofile, donefile, failfile, node_pk_hex, pair_sk_hex, model_sha_hex, submode):
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.bind(("127.0.0.1", 0))
    srv.listen(1)
    open(portfile, "w").write(f"{srv.getsockname()[1]}\n")
    srv.settimeout(90.0)
    ca, _ = srv.accept()
    srv.close()
    hub = Hub(QemuWire(ca))
    while not os.path.exists(gofile):
        hub.pump_once(0.02)

    node_pk = bytes.fromhex(node_pk_hex.strip())
    pair_sk = X25519PrivateKey.from_private_bytes(bytes.fromhex(pair_sk_hex.strip()))
    model_sha = bytes.fromhex(model_sha_hex.strip())

    try:
        if submode == "controls":
            # 1. Unpaired X25519 key -> Noise KK rejected
            evil_sk = X25519PrivateKey.generate()
            evil_eph = X25519PrivateKey.generate()
            hs_e = NoiseKK(evil_sk, evil_eph, node_pk, True, ai_cluster_prologue())
            m1_e = hs_e.write_m1()
            ce = HubTcpConn(hub, 46001, 51823)
            ce.connect()
            ce.send(struct.pack("<H", len(m1_e)) + m1_e)
            try:
                res = ce.recv_some(timeout=3.0)
                assert res == b"", f"unpaired AI peer got reply: {res!r}"
            except (TimeoutError, EOFError, RuntimeError):
                pass
            ce.close()
            say("ai-neg 1 ok: unpaired Noise KK peer rejected")

            # 2. Paired Noise KK status + valid job + bad model digest + over-budget
            c, buf, tx_k, rx_k = ai_noise_connect(hub, 46002, pair_sk, node_pk)
            tx_n = send_nf(c, tx_k, 0, bytes([REC_AI_STATUS_REQ]))
            st_r, rx_n = recv_nf(c, buf, rx_k, 0)
            assert st_r == ("status", 1, 0, 512, 1), f"unexpected status: {st_r!r}"
            c.close()

            c, buf, tx_k, rx_k = ai_noise_connect(hub, 46003, pair_sk, node_pk)
            bad_sha = bytes([model_sha[0] ^ 0xFF]) + model_sha[1:]
            tx_n = send_nf(c, tx_k, 0, encode_ai_job_req(11, bad_sha, 8, 2000, b"hi"))
            r_bad, _ = recv_nf(c, buf, rx_k, 0)
            assert r_bad == ("err", 11, ERR_DIGEST_UNTRUSTED), f"bad digest expected err 1, got {r_bad!r}"
            c.close()

            c, buf, tx_k, rx_k = ai_noise_connect(hub, 46004, pair_sk, node_pk)
            tx_n = send_nf(c, tx_k, 0, encode_ai_job_req(12, model_sha, 999, 2000, b"hi"))
            r_bgt, _ = recv_nf(c, buf, rx_k, 0)
            assert r_bgt == ("err", 12, ERR_BUDGET_EXCEEDED), f"over-budget expected err 2, got {r_bgt!r}"
            c.close()

            c, buf, tx_k, rx_k = ai_noise_connect(hub, 46005, pair_sk, node_pk)
            tx_n = send_nf(c, tx_k, 0, encode_ai_job_req(13, model_sha, 8, 50, b"hi"))
            r_to, _ = recv_nf(c, buf, rx_k, 0)
            assert r_to == ("err", 13, ERR_BUDGET_EXCEEDED), f"short timeout expected err 2, got {r_to!r}"
            c.close()

            c, buf, tx_k, rx_k = ai_noise_connect(hub, 46006, pair_sk, node_pk)
            tx_n = send_nf(c, tx_k, 0, encode_ai_job_req(14, model_sha, 8, 2000, b"hello asili cluster"))
            r_ok, _ = recv_nf(c, buf, rx_k, 0)
            assert r_ok[0] == "resp" and r_ok[1] == 14 and r_ok[2] == model_sha and r_ok[3] == 8 and len(r_ok[5]) > 0, r_ok
            c.close()
            say("ai-neg 2..5 ok: Status + DigestUntrusted + BudgetExceeded + valid AI_JOB_RESP")
        elif submode == "disabled":
            c, buf, tx_k, rx_k = ai_noise_connect(hub, 46010, pair_sk, node_pk)
            _ = send_nf(c, tx_k, 0, encode_ai_job_req(21, model_sha, 8, 2000, b"hi"))
            r_dis, _ = recv_nf(c, buf, rx_k, 0)
            assert r_dis == ("err", 21, ERR_WORKER_DISABLED), f"disabled expected err 4, got {r_dis!r}"
            c.close()
            say("ai-neg disabled ok: WorkerDisabled (4)")
        elif submode == "corrupt":
            c, buf, tx_k, rx_k = ai_noise_connect(hub, 46011, pair_sk, node_pk)
            _ = send_nf(c, tx_k, 0, encode_ai_job_req(22, model_sha, 8, 2000, b"hi"))
            r_cor, _ = recv_nf(c, buf, rx_k, 0)
            assert r_cor == ("err", 22, ERR_DIGEST_UNTRUSTED), f"corrupt .afriw expected err 1, got {r_cor!r}"
            c.close()
            say("ai-neg corrupt ok: tampered .afriw payload rejected DigestUntrusted (1)")
        else:
            raise ValueError(f"unknown submode {submode!r}")

        open(donefile, "w").write("done\n")
        return 0
    except Exception as exc:
        say(f"AI-NEG FAILED ({submode}): {exc!r}")
        open(failfile, "w").write(repr(exc) + "\n")
        return 1


def run_selftest():
    ask = X25519PrivateKey.generate()
    bsk = X25519PrivateKey.generate()
    ae = X25519PrivateKey.generate()
    be = X25519PrivateKey.generate()
    pro = ai_cluster_prologue()
    assert len(pro) == 26
    hi = NoiseKK(ask, ae, bsk.public_key().public_bytes(*RAW), True, pro)
    hr = NoiseKK(bsk, be, ask.public_key().public_bytes(*RAW), False, pro)
    m1 = hi.write_m1()
    hr.re = m1[:32]
    assert len(hi.e_pub) == 32
    sha = hashlib.sha256(b"afriw").digest()
    req = encode_ai_job_req(7, sha, 16, 2000, b"test prompt")
    assert req[0] == REC_AI_JOB_REQ and len(req) == 49 + 11
    hdrs = {
        "content-security-policy": EXPECTED_CSP,
        "x-content-type-options": "nosniff",
        "cache-control": "no-store",
        "referrer-policy": "no-referrer",
        "x-frame-options": "DENY",
    }
    verify_webmail_headers_and_html(hdrs, b"<html>&lt;script&gt;</html>")
    ck = verify_cookie_attrs("afri_wm=" + "a" * 32 + "." + "b" * 64 + "; HttpOnly; Secure; SameSite=Strict; Path=/webmail; Max-Age=900")
    assert ck.startswith("afri_wm=")
    say("WEBMAIL-AICLUSTER PEER SELFTEST OK")
    return 0


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--selftest", action="store_true")
    ap.add_argument("--mode", choices=["webmail", "badcert", "dual", "ai-neg"])
    ap.add_argument("args", nargs="*")
    ns = ap.parse_args()
    if ns.selftest:
        return run_selftest()
    if ns.mode == "dual":
        return run_dual(*ns.args[:4])
    if ns.mode == "ai-neg":
        return run_ai_neg(*ns.args[:8])
    if ns.mode in ("webmail", "badcert"):
        portfile, gofile, donefile, failfile, cert_pem, user, password = ns.args[:7]
        srv = socket.create_server(("127.0.0.1", 0))
        srv.settimeout(60.0)
        with open(portfile, "w") as f:
            f.write(str(srv.getsockname()[1]))
        conn_sock, _ = srv.accept()
        srv.close()
        wire = Wire(conn_sock)
        try:
            gmac = bootstrap_single_wire(wire, gofile)
            if ns.mode == "webmail":
                run_webmail(wire, gmac, cert_pem, user, password)
            else:
                run_badcert(wire, gmac, cert_pem, user, password)
            with open(donefile, "w") as f:
                f.write("PASS\n")
            say(f"PEER PASS ({ns.mode})")
            return 0
        except Exception as exc:
            say(f"PEER FAIL ({ns.mode}): {exc!r}")
            with open(failfile, "w") as f:
                f.write(repr(exc) + "\n")
            return 1
        finally:
            try:
                conn_sock.close()
            except Exception:
                pass
    ap.error("specify --selftest or --mode")


if __name__ == "__main__":
    sys.exit(main())
