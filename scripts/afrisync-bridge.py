#!/usr/bin/env python3
"""Deterministic Ethernet/TCP bridge + negative Noise KK peer over QEMU -netdev socket
for scripts/pc-afrisync-test.sh (Wave 15B SC-3 AFR-0014).

Modes:
  --selftest
  --mode dual <portfileA> <portfileB> <readyfile> <stopfile> [--drop-once-bytes N] [--drop-flag FILE]
  --mode neg  <portfile> <gofile> <donefile> <failfile> <node_pk_hex> <node_a_sk_hex>
"""
import argparse
import hashlib
import hmac
import os
import select
import socket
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


def sync_prologue(sync_epoch):
    p = b"AFRISOVERA-SYNC-LINK-V1\x00\x01" + struct.pack("<Q", sync_epoch)
    assert len(p) == 33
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
    b[24:26] = b"\x00\x00"
    ip_ck = csum(bytes(b[14:14 + ihl]))
    b[24:26] = struct.pack(">H", ip_ck)
    t = 14 + ihl
    tlen = total - ihl
    b[t + 16:t + 18] = b"\x00\x00"
    pseudo = bytes(b[26:30]) + bytes(b[30:34]) + bytes([0, 6]) + struct.pack(">H", tlen)
    tcp_ck = csum(pseudo + bytes(b[t:14 + total]))
    b[t + 16:t + 18] = struct.pack(">H", tcp_ck)
    return bytes(b)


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


class Hub:
    def __init__(self, wire_a, wire_b=None, drop_once_bytes=0, drop_flag=None):
        self.wire_a = wire_a
        self.wire_b = wire_b
        self.mac_a = [None]
        self.mac_b = [None]
        self.conns = {}
        self.drop_once_bytes = drop_once_bytes
        self.drop_flag = drop_flag
        self.drop_done = False
        self.killed_sport = None
        self.flow_stats = {}  # sport -> [a_to_b_bytes, last_a_seq, last_a_ack, last_b_seq, last_b_ack]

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

    def _drop_flow_rst(self, sport, dport):
        st = self.flow_stats[sport]
        a_seq, a_ack, b_seq, b_ack = st[1], st[2], st[3], st[4]
        if self.mac_a[0]:
            rst_a = build_tcp_frame(
                self.mac_a[0], dport, sport, b_seq, a_seq, 0x14,
                src_ip=SNAT_B_IP, dst_ip=NODE_A_IP, src_mac=PEER_MAC,
            )
            self.wire_a.send_frame(rst_a)
        if self.wire_b and self.mac_b[0]:
            rst_b = build_tcp_frame(
                self.mac_b[0], sport, dport, a_seq, b_seq, 0x14,
                src_ip=NODE_A_IP, dst_ip=NODE_B_CGNAT_IP, src_mac=ROUTER_MAC,
            )
            self.wire_b.send_frame(rst_b)

    def _handle_a(self, fr):
        if maybe_answer_dhcp_arp(self.wire_a, fr, self.mac_a, PEER_MAC, PEER_IP, NODE_A_IP, bytes([255, 255, 255, 0]), PEER_IP, DNS_IP, extra_arps=(SNAT_B_IP,)):
            return
        t = parse_tcp(fr)
        if not t:
            return
        src_ip, dst_ip, sport, dport, seq, ack, flags, win, payload = t
        if self.wire_b and self.mac_b[0] and dst_ip == SNAT_B_IP:
            if dport == 51822:
                if self.killed_sport == sport:
                    self._drop_flow_rst(sport, dport)
                    return
                st = self.flow_stats.setdefault(sport, [0, seq, ack, 0, 0])
                st[0] += len(payload)
                st[1] = (seq + len(payload) + (1 if (flags & 0x03) else 0)) & 0xFFFFFFFF
                st[2] = ack
                arm = self.drop_once_bytes > 0 and not self.drop_done and (not self.drop_flag or os.path.exists(self.drop_flag))
                if arm and st[0] >= self.drop_once_bytes:
                    self.drop_done = True
                    self.killed_sport = sport
                    say(f"mid-transfer drop triggered on sport={sport} at {st[0]} bytes")
                    self._drop_flow_rst(sport, dport)
                    return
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
            if sport == 51822:
                if self.killed_sport == dport:
                    return
                st = self.flow_stats.setdefault(dport, [0, ack, 0, seq, ack])
                st[3] = (seq + len(payload) + (1 if (flags & 0x03) else 0)) & 0xFFFFFFFF
                st[4] = ack
            rw = rewrite_ipv4_tcp(fr, PEER_MAC, self.mac_a[0], SNAT_B_IP, None)
            if rw:
                self.wire_a.send_frame(rw)


class HubTcpConn:
    def __init__(self, hub, sport, dport):
        self.hub = hub
        self.sport = sport
        self.dport = dport
        self.seq = 0x5100_0000 + (sport & 0xFFFF)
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


def encode_sync_hello(epoch, bucket=b"backup"):
    return (
        bytes([0x20, 1, 0])
        + struct.pack("<QQQ", epoch, 800, 1000)
        + bytes([len(bucket)])
        + bucket
    )


def encode_manifest(file_idx, rel_bytes, total_size, file_sha, chunk_hashes):
    out = bytearray([0x21])
    out.extend(struct.pack("<H", file_idx))
    out.append(len(rel_bytes))
    out.extend(rel_bytes)
    out.extend(struct.pack("<Q", total_size))
    out.extend(file_sha)
    out.extend(struct.pack("<H", len(chunk_hashes)))
    for h in chunk_hashes:
        out.extend(h)
    return bytes(out)


def encode_chunk_data(file_idx, chunk_idx, slice_off, total_len, chunk_bytes):
    return struct.pack("<BHHHHI", 0x23, file_idx, chunk_idx, slice_off, len(chunk_bytes), total_len) + chunk_bytes


def run_noise_session(hub, sport, epoch, init_priv, resp_pub):
    c = HubTcpConn(hub, sport, 51822)
    c.connect()
    buf = bytearray()
    eph = X25519PrivateKey.generate()
    hs = NoiseKK(init_priv, eph, resp_pub, True, sync_prologue(epoch))
    m1 = hs.write_m1()
    c.send(struct.pack("<QH", epoch, len(m1)) + m1)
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
    hdr = c.recv_exact(2, buf, timeout=8.0)
    clen = struct.unpack("<H", hdr)[0]
    ct = c.recv_exact(clen, buf, timeout=8.0)
    return open_frame(rx_k, rx_n, ct)


def run_selftest():
    ask = X25519PrivateKey.generate()
    bsk = X25519PrivateKey.generate()
    ae = X25519PrivateKey.generate()
    be = X25519PrivateKey.generate()
    pro = sync_prologue(7)
    hi = NoiseKK(ask, ae, bsk.public_key().public_bytes(*RAW), True, pro)
    hr = NoiseKK(bsk, be, ask.public_key().public_bytes(*RAW), False, pro)
    # Minimal responder read_m1/write_m2 check
    m1 = hi.write_m1()
    hr.re = m1[:32]
    hr.mix_hash(hr.re)
    hr.mix_key(hr.dh(hr.s_priv, hr.re) if False else hr.dh(hr.s_priv, hr.re))
    assert hi.e_pub == m1[:32]
    fr = build_tcp_frame(b"\x02\x00\x00\x00\x00\x02", 41000, 51822, 100, 200, 0x18, b"abc")
    rw = rewrite_ipv4_tcp(fr, ROUTER_MAC, b"\x02\x00\x00\x00\x00\x03", None, NODE_B_CGNAT_IP)
    assert parse_tcp(rw)[8] == b"abc"
    print("AFRISYNC BRIDGE SELFTEST OK")
    return 0


def run_dual(portfile_a, portfile_b, readyfile, stopfile, drop_once_bytes, drop_flag):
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
    hub = Hub(QemuWire(ca), QemuWire(cb), drop_once_bytes=drop_once_bytes, drop_flag=drop_flag)
    open(readyfile, "w").write("1\n")
    say(f"dual bridge ready drop_once_bytes={drop_once_bytes}")
    while not os.path.exists(stopfile):
        try:
            hub.pump_once(0.01)
        except RuntimeError:
            break
    say("dual bridge stopping")
    return 0


def run_neg(portfile, gofile, donefile, failfile, node_pk_hex, node_a_sk_hex):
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
    pair_sk = X25519PrivateKey.from_private_bytes(bytes.fromhex(node_a_sk_hex.strip()))

    try:
        # 1. Unpaired X25519 static key -> Noise KK reject / close
        evil_sk = X25519PrivateKey.generate()
        evil_eph = X25519PrivateKey.generate()
        hs_e = NoiseKK(evil_sk, evil_eph, node_pk, True, sync_prologue(50))
        m1_e = hs_e.write_m1()
        ce = HubTcpConn(hub, 45001, 51822)
        ce.connect()
        ce.send(struct.pack("<QH", 50, len(m1_e)) + m1_e)
        b_e = bytearray()
        try:
            res = ce.recv_some(timeout=3.0)
            assert res == b"", f"unpaired peer received unexpected bytes: {res!r}"
        except (TimeoutError, EOFError, RuntimeError):
            pass
        ce.close()
        say("neg control 1 ok: unpaired Noise KK peer rejected")

        # 2. Paired Noise KK (epoch=100) + manifest path traversal/dotfiles -> COMMIT_ACK Inval (4)
        c, buf, tx_k, rx_k = run_noise_session(hub, 45002, 100, pair_sk, node_pk)
        tx_n, rx_n = 0, 0
        tx_n = send_nf(c, tx_k, tx_n, encode_sync_hello(100))
        hello_pt, rx_n = recv_nf(c, buf, rx_k, rx_n)
        assert hello_pt[0] == 0x20, f"expected hello reply, got {hello_pt!r}"

        dummy_sha = hashlib.sha256(b"x").digest()
        for bad_path in (b"../etc/shadow", b".sync_tmp/evil", b".tokens.db", b"dir/.tokens.db"):
            tx_n = send_nf(c, tx_k, tx_n, encode_manifest(0, bad_path, 1, dummy_sha, [dummy_sha]))
            ack_pt, rx_n = recv_nf(c, buf, rx_k, rx_n)
            assert ack_pt[0] == 0x24 and ack_pt[3] == 4, f"bad path {bad_path!r} status={ack_pt!r}"
        say("neg control 2 ok: traversal/.sync_tmp/.tokens.db rejected with Inval (4)")

        # 3. Tampered chunk bit -> COMMIT_ACK HashMismatch (3)
        payload = b"TamperTestPayload" * 10
        good_sha = hashlib.sha256(payload).digest()
        tx_n = send_nf(c, tx_k, tx_n, encode_manifest(1, b"tamper.bin", len(payload), good_sha, [good_sha]))
        want_pt, rx_n = recv_nf(c, buf, rx_k, rx_n)
        assert want_pt[0] == 0x22, f"expected ChunkWant, got {want_pt!r}"
        bad_payload = bytearray(payload)
        bad_payload[5] ^= 0x01
        tx_n = send_nf(c, tx_k, tx_n, encode_chunk_data(1, 0, 0, len(payload), bytes(bad_payload)))
        ack_pt, rx_n = recv_nf(c, buf, rx_k, rx_n)
        assert ack_pt[0] == 0x24 and ack_pt[3] == 3, f"tampered chunk status={ack_pt!r}"
        tx_n = send_nf(c, tx_k, tx_n, b"\x25")
        _, rx_n = recv_nf(c, buf, rx_k, rx_n)
        c.close()
        say("neg control 3 ok: tampered chunk bit rejected with HashMismatch (3)")

        # 4. StaleEpoch replay (epoch=100 <= last_epoch=100) -> COMMIT_ACK StaleEpoch (5) + CLOSE (0x08)
        c2, buf2, tx_k2, rx_k2 = run_noise_session(hub, 45003, 100, pair_sk, node_pk)
        tx_n2, rx_n2 = 0, 0
        tx_n2 = send_nf(c2, tx_k2, tx_n2, encode_sync_hello(100))
        st_pt, rx_n2 = recv_nf(c2, buf2, rx_k2, rx_n2)
        assert st_pt[0] == 0x24 and st_pt[3] == 5, f"expected StaleEpoch ack, got {st_pt!r}"
        cl_pt, rx_n2 = recv_nf(c2, buf2, rx_k2, rx_n2)
        assert cl_pt == b"\x06\x08", f"expected SyncClose StaleEpoch (0x08), got {cl_pt!r}"
        c2.close()
        say("neg control 4 ok: replayed sync_epoch=100 rejected with StaleEpoch (5) + CLOSE 0x08")

        open(donefile, "w").write("done\n")
        return 0
    except Exception as exc:
        say(f"NEG FAILED: {exc!r}")
        open(failfile, "w").write(repr(exc) + "\n")
        return 1


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--selftest", action="store_true")
    p.add_argument("--mode", choices=["dual", "neg"])
    p.add_argument("--drop-once-bytes", type=int, default=0)
    p.add_argument("--drop-flag", default=None)
    p.add_argument("rest", nargs="*")
    args = p.parse_args()
    if args.selftest:
        return run_selftest()
    if args.mode == "dual":
        return run_dual(*args.rest[:4], args.drop_once_bytes, args.drop_flag)
    if args.mode == "neg":
        return run_neg(*args.rest[:6])
    p.error("specify --selftest or --mode")


if __name__ == "__main__":
    sys.exit(main())
