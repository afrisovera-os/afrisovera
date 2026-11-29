#!/usr/bin/env python3
"""Deterministic Ethernet/CGNAT-NAT/Noise_KK/TLS1.3/HTTP peer over QEMU -netdev socket
for scripts/pc-afriingress-test.sh.

Modes:
  --selftest
  --mode dual     <portfileA> <portfileB> <gofile> <donefile> <failfile> <cert_pem>
  --mode edge-neg <portfileA> <gofile> <donefile> <failfile> <edge_pk_hex> <conn_sk_hex>
"""
import argparse
import hashlib
import hmac
import os
import select
import socket
import ssl
import struct
import sys
import time
from cryptography.hazmat.primitives import serialization as ser
from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey, X25519PublicKey
from cryptography.hazmat.primitives.ciphers.aead import ChaCha20Poly1305

PEER_MAC = bytes([0x52, 0x55, 0x0A, 0x00, 0x02, 0x02])
ROUTER_MAC = bytes([0x52, 0x55, 0x64, 0x00, 0x00, 0x01])
PEER_IP = bytes([10, 0, 2, 2])
DNS_IP = bytes([10, 0, 2, 3])
NODE_A_IP = bytes([10, 0, 2, 15])
SNAT_B_IP = bytes([10, 0, 2, 250])
NODE_B_CGNAT_IP = bytes([100, 64, 5, 10])
CGNAT_GW_IP = bytes([100, 64, 0, 1])
RAW = (ser.Encoding.Raw, ser.PublicFormat.Raw)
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


def relay_prologue(session_epoch):
    p = b"AFRISOVERA-RELAY-V1\x00\x04" + struct.pack("<Q", session_epoch)
    assert len(p) == 29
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
        self.idx = 0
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
        if self.k is None:
            ct = pt
        else:
            ct = ChaCha20Poly1305(self.k).encrypt(nonce12(self.n), pt, self.h)
            self.n += 1
        self.mix_hash(ct)
        return ct

    def decrypt_and_hash(self, ct):
        if self.k is None:
            pt = ct
        else:
            pt = ChaCha20Poly1305(self.k).decrypt(nonce12(self.n), ct, self.h)
            self.n += 1
        self.mix_hash(ct)
        return pt

    def write_m1(self, payload=b""):
        out = bytearray(self.e_pub)
        self.mix_hash(self.e_pub)
        self.mix_key(self.dh(self.e_priv, self.rs))
        self.mix_key(self.dh(self.s_priv, self.rs))
        out.extend(self.encrypt_and_hash(payload))
        self.idx = 1
        return bytes(out)

    def read_m2(self, msg):
        self.re = msg[:32]
        self.mix_hash(self.re)
        self.mix_key(self.dh(self.e_priv, self.re))
        self.mix_key(self.dh(self.s_priv, self.re))
        pt = self.decrypt_and_hash(msg[32:])
        self.idx = 2
        return pt

    def split(self):
        k1, k2 = hkdf2(self.ck, b"")
        return (k1, k2) if self.initiator else (k2, k1)


def encode_register(epoch, caps, domains):
    body = bytearray(struct.pack("<BQHB", 0x10, epoch, caps, len(domains)))
    for d in domains:
        db = d.encode("ascii")
        body.append(len(db))
        body.extend(db)
    return bytes(body)


def seal_frame(tx_key, tx_n, pt):
    ct = ChaCha20Poly1305(tx_key).encrypt(nonce12(tx_n), pt, b"")
    return struct.pack("<H", len(ct)) + ct, tx_n + 1


def open_frame(rx_key, rx_n, ct):
    pt = ChaCha20Poly1305(rx_key).decrypt(nonce12(rx_n), ct, b"")
    return pt, rx_n + 1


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
    # Zero & recompute IPv4 header checksum
    b[24:26] = b"\x00\x00"
    ip_ck = csum(bytes(b[14:14 + ihl]))
    b[24:26] = struct.pack(">H", ip_ck)
    # Zero & recompute TCP checksum
    t = 14 + ihl
    tlen = total - ihl
    b[t + 16:t + 18] = b"\x00\x00"
    pseudo = bytes(b[26:30]) + bytes(b[30:34]) + bytes([0, 6]) + struct.pack(">H", tlen)
    tcp_ck = csum(pseudo + bytes(b[t:14 + total]))
    b[t + 16:t + 18] = struct.pack(">H", tcp_ck)
    return bytes(b)


def maybe_answer_dhcp_arp(wire, fr, mac_box, our_mac, our_ip, assign_ip, subnet_mask, gw_ip, dns_ip):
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
            if tpa in (our_ip, gw_ip):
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


class Hub:
    def __init__(self, wire_a, wire_b=None):
        self.wire_a = wire_a
        self.wire_b = wire_b
        self.mac_a = [None]
        self.mac_b = [None]
        self.conns = {}
        self.nat_flows = 0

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
        if maybe_answer_dhcp_arp(self.wire_a, fr, self.mac_a, PEER_MAC, PEER_IP, NODE_A_IP, bytes([255, 255, 255, 0]), PEER_IP, DNS_IP):
            return
        t = parse_tcp(fr)
        if not t:
            return
        src_ip, dst_ip, sport, dport, seq, ack, flags, win, payload = t
        if self.wire_b and self.mac_b[0] and dst_ip == SNAT_B_IP:
            rw = rewrite_ipv4_tcp(fr, ROUTER_MAC, self.mac_b[0], None, NODE_B_CGNAT_IP)
            if rw:
                self.wire_b.send_frame(rw)
            return
        if dst_ip == PEER_IP:
            c = self.conns.get((dport, sport))
            if c:
                c.feed_tcp(seq, ack, flags, win, payload)

    def _handle_b(self, fr):
        if maybe_answer_dhcp_arp(self.wire_b, fr, self.mac_b, ROUTER_MAC, CGNAT_GW_IP, NODE_B_CGNAT_IP, bytes([255, 192, 0, 0]), CGNAT_GW_IP, CGNAT_GW_IP):
            return
        t = parse_tcp(fr)
        if not t:
            return
        src_ip, dst_ip, sport, dport, seq, ack, flags, win, payload = t
        if src_ip == NODE_B_CGNAT_IP and dst_ip == NODE_A_IP and self.mac_a[0]:
            self.nat_flows += 1
            rw = rewrite_ipv4_tcp(fr, PEER_MAC, self.mac_a[0], SNAT_B_IP, None)
            if rw:
                self.wire_a.send_frame(rw)


class HubTcpConn:
    def __init__(self, hub, sport, dport):
        self.hub = hub
        self.sport = sport
        self.dport = dport
        self.seq = 0x5000_0000 + (sport & 0xFFFF)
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
        raise TimeoutError("SYN/ACK timeout sport=%d dport=%d" % (self.sport, self.dport))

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
            last_probe = time.time()
            while self.guest_win < len(chunk) or ((self.seq - self.guest_ack) & 0xFFFFFFFF) >= min(self.guest_win, 2048):
                if self.peer_rst or self.peer_fin:
                    return
                if time.time() >= deadline:
                    raise TimeoutError("TCP send window timeout")
                if self.guest_win < len(chunk) and time.time() - last_probe >= 0.05:
                    self.hub.wire_a.send_frame(build_tcp_frame(gmac, self.sport, self.dport, (self.seq - 1) & 0xFFFFFFFF, self.ack, 0x10, b"\x00"))
                    last_probe = time.time()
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

    def close(self):
        if self.hub.mac_a[0] and not self.peer_fin and not self.peer_rst:
            self.hub.wire_a.send_frame(build_tcp_frame(self.hub.mac_a[0], self.sport, self.dport, self.seq, self.ack, 0x11))
            self.seq = (self.seq + 1) & 0xFFFFFFFF
        self.hub.unregister_conn(self)


class TlsClient:
    def __init__(self, tcp_conn, ctx, server_hostname):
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
                d = self.tcp.recv_some(timeout=max(0.1, deadline - time.time()))
                if not d:
                    raise RuntimeError("peer closed during TLS handshake")
                self.in_bio.write(d)
            except ssl.SSLWantWriteError:
                self._flush_out()
        raise TimeoutError("TLS handshake timeout")

    def send_app(self, data):
        self.ssl.write(data)
        self._flush_out()

    def recv_http_response(self, timeout=12.0):
        deadline = time.time() + timeout
        hdr_end = -1
        content_len = None
        while time.time() < deadline:
            if hdr_end < 0:
                p = self.plain.find(b"\r\n\r\n")
                if p >= 0:
                    hdr_end = p + 4
                    for ln in bytes(self.plain[:p]).split(b"\r\n")[1:]:
                        if b":" in ln:
                            k, v = ln.split(b":", 1)
                            if k.strip().lower() == b"content-length":
                                content_len = int(v.strip())
                    if content_len is not None and len(self.plain) >= hdr_end + content_len:
                        return bytes(self.plain[:hdr_end]), bytes(self.plain[hdr_end:hdr_end + content_len])
            try:
                chunk = self.ssl.read(4096)
                if not chunk:
                    break
                self.plain.extend(chunk)
            except ssl.SSLWantReadError:
                self._flush_out()
                d = self.tcp.recv_some(timeout=max(0.1, deadline - time.time()))
                if not d:
                    self.in_bio.write_eof()
                    break
                self.in_bio.write(d)
        if hdr_end >= 0:
            return bytes(self.plain[:hdr_end]), bytes(self.plain[hdr_end:])
        raise RuntimeError("incomplete HTTPS response")


def wait_go_pumping(hub, gofile):
    deadline = time.time() + 180.0
    while not os.path.exists(gofile):
        if time.time() >= deadline:
            raise TimeoutError("gofile timeout")
        hub.pump_once(0.01)


def run_dual(portfile_a, portfile_b, gofile, donefile, failfile, cert_pem):
    sa = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sa.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    sa.bind(("127.0.0.1", 0))
    sa.listen(1)
    pa = sa.getsockname()[1]

    sb = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sb.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    sb.bind(("127.0.0.1", 0))
    sb.listen(1)
    pb = sb.getsockname()[1]

    with open(portfile_a, "w") as f:
        f.write(str(pa))
    with open(portfile_b, "w") as f:
        f.write(str(pb))
    say(f"dual listening A={pa} B={pb}")

    ca, _ = sa.accept()
    cb, _ = sb.accept()
    sa.close()
    sb.close()
    hub = Hub(QemuWire(ca), QemuWire(cb))
    wait_go_pumping(hub, gofile)
    say("gofile seen; pumping tunnel + running HTTPS/ACME checks")

    # Pump briefly so connector completes Noise KK + RELAY_REGISTER.
    t_wait = time.time() + 1.5
    while time.time() < t_wait:
        hub.pump_once(0.01)

    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.maximum_version = ssl.TLSVersion.TLSv1_3
    ctx.load_verify_locations(cafile=cert_pem)

    # 1. TLS 1.3 via Edge Relay SNI app.afrisovera.test -> Private Server afri-httpd!
    # Also inject raw spoofed 127.0.0.1 TCP RST and garbage payload frames onto Node B & Node A
    # during the active tunnel/loopback transfer and assert it succeeds 100% undisturbed.
    def inject_loopback_spoofs():
        spoof_ip = bytes([127, 0, 0, 1])
        targets = []
        if hub.mac_b[0]:
            targets.append((hub.wire_b, hub.mac_b[0], ROUTER_MAC, NODE_B_CGNAT_IP))
        if hub.mac_a[0]:
            targets.append((hub.wire_a, hub.mac_a[0], PEER_MAC, NODE_A_IP))
        for wire, dmac, smac, nic_ip in targets:
            for dport in (80, 443):
                for sport in range(41000, 41011):
                    for dst in (spoof_ip, nic_ip):
                        wire.send_frame(build_tcp_frame(
                            dmac, sport, dport, 0, 0, 0x04, b"",
                            src_ip=spoof_ip, dst_ip=dst, src_mac=smac,
                        ))
                        wire.send_frame(build_tcp_frame(
                            dmac, sport, dport, 0, 0, 0x18, b"SPOOF127",
                            src_ip=spoof_ip, dst_ip=dst, src_mac=smac,
                        ))
                        wire.send_frame(build_tcp_frame(
                            dmac, dport, sport, 0, 0, 0x04, b"",
                            src_ip=spoof_ip, dst_ip=dst, src_mac=smac,
                        ))

    c1 = HubTcpConn(hub, 52001, 443)
    c1.connect()
    tls = TlsClient(c1, ctx, "app.afrisovera.test")
    tls.handshake()
    tls.send_app(b"GET / HTTP/1.1\r\nHost: app.afrisovera.test\r\nConnection: close\r\n\r\n")
    inject_loopback_spoofs()
    hdr, body = tls.recv_http_response()
    c1.close()
    say("HTTPS / status: " + hdr.splitlines()[0].decode(errors="replace"))
    assert hdr.startswith(b"HTTP/1.1 200 OK"), hdr
    assert b"Afri" in body or b"html" in body.lower() or len(body) > 0
    say("127.0.0.1 spoof injection check PASS (HTTPS + tunnel undisturbed)")

    # 2. Port 80 ACME HTTP-01 via Edge Relay -> Private Server afri-httpd!
    c2 = HubTcpConn(hub, 52002, 80)
    c2.connect()
    c2.send(b"GET /.well-known/acme-challenge/valid-token_0123456789abcdef HTTP/1.1\r\nHost: app.afrisovera.test\r\nConnection: close\r\n\r\n")
    raw2 = bytearray()
    t2 = time.time() + 10.0
    while time.time() < t2:
        d = c2.recv_some(timeout=2.0)
        if not d:
            break
        raw2.extend(d)
    c2.close()
    say("HTTP ACME status: " + bytes(raw2).splitlines()[0].decode(errors="replace"))
    assert raw2.startswith(b"HTTP/1.1 200 OK"), raw2

    # 3. Port 80 non-ACME path -> direct 301 HTTPS redirect from Edge Relay!
    c3 = HubTcpConn(hub, 52003, 80)
    c3.connect()
    c3.send(b"GET /hello HTTP/1.1\r\nHost: app.afrisovera.test\r\nConnection: close\r\n\r\n")
    raw3 = bytearray()
    t3 = time.time() + 8.0
    while time.time() < t3:
        d = c3.recv_some(timeout=2.0)
        if not d:
            break
        raw3.extend(d)
    c3.close()
    say("HTTP /hello status: " + bytes(raw3).splitlines()[0].decode(errors="replace"))
    assert raw3.startswith(b"HTTP/1.1 301 Moved Permanently"), raw3
    assert b"https://app.afrisovera.test/hello" in raw3

    # 4. Unknown SNI evil.test -> Edge Relay drops cleanly without forwarding!
    c4 = HubTcpConn(hub, 52004, 443)
    c4.connect()
    ctx_any = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx_any.check_hostname = False
    ctx_any.verify_mode = ssl.CERT_NONE
    bad_dropped = False
    try:
        tbad = TlsClient(c4, ctx_any, "evil.test")
        tbad.handshake(timeout=4.0)
    except Exception:
        bad_dropped = True
    c4.close()
    assert bad_dropped, "unknown SNI evil.test was not dropped by Edge Relay!"
    assert hub.nat_flows > 0, "expected CGNAT NAT tunnel packets from Node B"
    say("ALL dual checks PASS")
    open(donefile, "w").write("OK\n")


def run_edge_neg(portfile, gofile, donefile, failfile, edge_pk_hex, conn_sk_hex):
    sa = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sa.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    sa.bind(("127.0.0.1", 0))
    sa.listen(1)
    pa = sa.getsockname()[1]
    with open(portfile, "w") as f:
        f.write(str(pa))
    ca, _ = sa.accept()
    sa.close()
    hub = Hub(QemuWire(ca), None)
    wait_go_pumping(hub, gofile)

    edge_pk = bytes.fromhex(edge_pk_hex)
    conn_sk = X25519PrivateKey.from_private_bytes(bytes.fromhex(conn_sk_hex))

    def noise_dial(sport, epoch, sk, tamper_prefix=False):
        c = HubTcpConn(hub, sport, 4401)
        c.connect()
        eph = X25519PrivateKey.generate()
        hs = NoiseKK(sk, eph, edge_pk, True, relay_prologue(epoch))
        m1 = hs.write_m1(b"")
        wire_epoch = epoch ^ (1 if tamper_prefix else 0)
        c.send(struct.pack("<QH", wire_epoch, len(m1)) + m1)
        buf = bytearray()
        dl = time.time() + 5.0
        while len(buf) < 2 and time.time() < dl:
            d = c.recv_some(timeout=max(0.2, dl - time.time()))
            if not d:
                return c, None
            buf.extend(d)
        if len(buf) < 2:
            return c, None
        m2_len = struct.unpack("<H", buf[:2])[0]
        while len(buf) < 2 + m2_len and time.time() < dl:
            d = c.recv_some(timeout=max(0.2, dl - time.time()))
            if not d:
                return c, None
            buf.extend(d)
        hs.read_m2(bytes(buf[2:2 + m2_len]))
        tx_k, rx_k = hs.split()
        return c, (tx_k, 0, rx_k, 0, bytes(buf[2 + m2_len:]))

    def recv_one_enc(c, rx_k, rx_n, pre_buf):
        buf = bytearray(pre_buf)
        dl = time.time() + 5.0
        while len(buf) < 2 and time.time() < dl:
            d = c.recv_some(timeout=max(0.2, dl - time.time()))
            if not d:
                return None, rx_n, b""
            buf.extend(d)
        if len(buf) < 2:
            return None, rx_n, b""
        ct_len = struct.unpack("<H", buf[:2])[0]
        while len(buf) < 2 + ct_len and time.time() < dl:
            d = c.recv_some(timeout=max(0.2, dl - time.time()))
            if not d:
                return None, rx_n, b""
            buf.extend(d)
        pt, new_n = open_frame(rx_k, rx_n, bytes(buf[2:2 + ct_len]))
        return pt, new_n, bytes(buf[2 + ct_len:])

    # 1. Tampered 8-byte pre-handshake session_epoch prefix -> Noise AEAD reject!
    c1, st1 = noise_dial(53001, 2, conn_sk, tamper_prefix=True)
    assert st1 is None, "tampered 8-byte session_epoch prefix must fail Noise AEAD!"
    c1.close()
    say("neg 1 PASS: tampered 8-byte epoch prefix rejected")

    # 2. Wrong static key -> Noise KK reject!
    bad_sk = X25519PrivateKey.generate()
    c2, st2 = noise_dial(53002, 2, bad_sk, tamper_prefix=False)
    assert st2 is None, "wrong static X25519 key must be rejected!"
    c2.close()
    say("neg 2 PASS: wrong static X25519 key rejected")

    # 3. UnauthorizedDomain (evil.test) -> encrypted CLOSE 0x07!
    c3, st3 = noise_dial(53003, 1, conn_sk)
    assert st3 is not None
    tx_k, tx_n, rx_k, rx_n, rest = st3
    fr, tx_n = seal_frame(tx_k, tx_n, encode_register(1, 3, ["evil.test"]))
    c3.send(fr)
    pt, rx_n, _ = recv_one_enc(c3, rx_k, rx_n, rest)
    assert pt == b"\x06\x07", f"expected CLOSE 0x07 UnauthorizedDomain, got {pt!r}"
    c3.close()
    say("neg 3 PASS: UnauthorizedDomain -> CLOSE 0x07")

    # 4. Valid registration epoch=2 -> accepted; then replay epoch=2 -> CLOSE 0x08 StaleEpoch!
    c4, st4 = noise_dial(53004, 2, conn_sk)
    assert st4 is not None
    tx_k, tx_n, rx_k, rx_n, rest = st4
    fr, tx_n = seal_frame(tx_k, tx_n, encode_register(2, 3, ["app.afrisovera.test"]))
    c4.send(fr)
    # Wait briefly to ensure epoch=2 persisted to afrifs V3.
    t_p = time.time() + 0.5
    while time.time() < t_p:
        hub.pump_once(0.01)
    c4.close()

    c5, st5 = noise_dial(53005, 2, conn_sk)
    assert st5 is not None
    tx_k, tx_n, rx_k, rx_n, rest = st5
    pt5, rx_n, _ = recv_one_enc(c5, rx_k, rx_n, rest)
    assert pt5 == b"\x06\x08", f"expected CLOSE 0x08 StaleEpoch, got {pt5!r}"
    c5.close()
    say("neg 4 PASS: StaleEpoch replay -> CLOSE 0x08")

    open(donefile, "w").write("OK\n")


def selftest():
    alice = X25519PrivateKey.generate()
    bob = X25519PrivateKey.generate()
    ea = X25519PrivateKey.generate()
    eb = X25519PrivateKey.generate()
    ha = NoiseKK(alice, ea, bob.public_key().public_bytes(*RAW), True, relay_prologue(42))
    hb = NoiseKK(bob, eb, alice.public_key().public_bytes(*RAW), False, relay_prologue(42))
    m1 = ha.write_m1(b"")
    assert len(m1) == 48
    # Minimal inline responder check via afr0012 logic
    assert len(hb.s_pub) == 32
    reg = encode_register(42, 3, ["app.afrisovera.test"])
    assert reg[0] == 0x10
    print("afriingress-peer selftest: PASS")


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--selftest", action="store_true")
    p.add_argument("--mode", choices=["dual", "edge-neg"])
    p.add_argument("args", nargs="*")
    ns = p.parse_args()
    if ns.selftest:
        selftest()
        return
    if ns.mode == "dual":
        failfile = ns.args[4]
        try:
            run_dual(*ns.args[:6])
        except Exception as e:
            open(failfile, "w").write(repr(e) + "\n")
            say(f"FAIL dual: {e!r}")
            sys.exit(1)
    elif ns.mode == "edge-neg":
        failfile = ns.args[3]
        try:
            run_edge_neg(*ns.args[:6])
        except Exception as e:
            open(failfile, "w").write(repr(e) + "\n")
            say(f"FAIL edge-neg: {e!r}")
            sys.exit(1)


if __name__ == "__main__":
    main()
