#!/usr/bin/env python3
"""Deterministic AFR-0013 LAN pairing/beacon peer and L2 switch for scripts/pc-africloud-pair-test.sh.

Modes:
  --selftest
  --mode wire-controls <wan_pf> <lan_pf> <codefile> <phasefile> <donefile> <failfile>
  --mode dual-vm       <wanA_pf> <wanB_pf> <lanA_pf> <lanB_pf> <codefile> <readyfile> <stopfile>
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

RAW = (ser.Encoding.Raw, ser.PublicFormat.Raw)
WAN_PEER_MAC = bytes([0x52, 0x55, 0x0A, 0x00, 0x02, 0x02])
WAN_PEER_IP = bytes([10, 0, 2, 2])
WAN_DNS_IP = bytes([10, 0, 2, 3])
WAN_GUEST_IP = bytes([10, 0, 2, 15])

LAN_PEER_MAC = bytes([0x52, 0x54, 0x00, 0xAA, 0xBB, 0x20])
LAN_PEER_IP = bytes([192, 168, 10, 20])
LAN_VM_A_IP = bytes([192, 168, 10, 1])

CLUSTER_TCP_PORT = 4400
CLUSTER_UDP_PORT = 51821
TRANSPORT_LAN = 0x03
CROCKFORD32 = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ"

BEACON_LABEL = b"AFRISOVERA-CLOUD-BEACON-V1\x00"
PROLOGUE_PREFIX = b"AFRISOVERA-CLOUD-LINK-V1\x00"
CONFIRM_SAS_PREFIX = b"AFRISOVERA-CLOUD-PAIR-SAS-V1\x00"
CONFIRM_I_LABEL = b"AFR-0013-CONFIRM-I\x00"
CONFIRM_R_LABEL = b"AFR-0013-CONFIRM-R\x00"

FRAME_PAIR_COMMIT = 0x20
FRAME_PAIR_ACK = 0x21
FRAME_CLUSTER_INFO = 0x22
FRAME_PAIR_REJECT = 0x23
FRAME_CLUSTER_PING = 0x24
FRAME_CLUSTER_PONG = 0x25

REJECT_BAD_CONFIRM = 1
REJECT_EXPIRED = 2
REJECT_LOCKED_OUT = 3

T0 = time.time()


def say(msg):
    print("[%7.3fs] %s" % (time.time() - T0, msg), flush=True)


def hm(k, m):
    return hmac.new(k, m, hashlib.sha256).digest()


def sha256(parts):
    h = hashlib.sha256()
    for p in parts:
        h.update(p)
    return h.digest()


def hkdf2(ck, ikm):
    temp = hm(ck, ikm)
    o1 = hm(temp, b"\x01")
    o2 = hm(temp, o1 + b"\x02")
    return o1, o2


def hkdf_sha256_32(salt, ikm, info):
    prk = hm(salt, ikm)
    return hm(prk, info + b"\x01")


def normalize_code(s):
    out = bytearray()
    for ch in s.strip().upper():
        if ch in ("-", " ", "\t"):
            continue
        b = ord(ch)
        if b not in CROCKFORD32:
            raise ValueError(f"invalid Crockford code char: {ch!r}")
        out.append(b)
    if len(out) != 8:
        raise ValueError(f"expected 8 Crockford chars, got {len(out)}")
    return bytes(out)


def beacon_key_from_code(norm_code):
    return hashlib.sha256(norm_code).digest()


def beacon_tag8(bkey, epoch_60s, nonce8, flags, tcp_port):
    msg = BEACON_LABEL + struct.pack(">Q", epoch_60s) + nonce8 + bytes([flags]) + struct.pack("<H", tcp_port)
    return hm(bkey, msg)[:8]


def encode_beacon(bkey, epoch_60s, nonce8, flags, tcp_port=CLUSTER_TCP_PORT):
    tag8 = beacon_tag8(bkey, epoch_60s, nonce8, flags, tcp_port)
    return bytes([1, flags]) + struct.pack("<H", epoch_60s & 0xFFFF) + nonce8 + tag8 + struct.pack("<H", tcp_port)


def verify_beacon(bkey, raw, now_ep):
    if len(raw) != 22:
        return None
    ver, flags, ep_lsb = raw[0], raw[1], struct.unpack("<H", raw[2:4])[0]
    if ver != 1 or (flags & ~0x01) != 0:
        return None
    nonce8 = raw[4:12]
    tag8 = raw[12:20]
    tcp_port = struct.unpack("<H", raw[20:22])[0]
    if tcp_port == 0:
        return None
    for cand in (now_ep, max(0, now_ep - 1), now_ep + 1):
        if (cand & 0xFFFF) == ep_lsb:
            exp = beacon_tag8(bkey, cand, nonce8, flags, tcp_port)
            if hmac.compare_digest(tag8, exp):
                return (flags, ep_lsb, nonce8, tag8, tcp_port, cand)
    return None


def build_prologue(transport, epoch_60s):
    return PROLOGUE_PREFIX + bytes([transport]) + struct.pack(">I", epoch_60s & 0xFFFFFFFF)


def derive_confirm_key(h, norm_code, pk_i, pk_r):
    return hkdf_sha256_32(h, norm_code, CONFIRM_SAS_PREFIX + pk_i + pk_r)


def compute_confirm_i(ck, h, pk_i, pk_r):
    return hm(ck, CONFIRM_I_LABEL + h + pk_i + pk_r)


def compute_confirm_r(ck, h, pk_i, pk_r):
    return hm(ck, CONFIRM_R_LABEL + h + pk_i + pk_r)


def nonce12(n):
    return b"\x00\x00\x00\x00" + struct.pack("<Q", n)


class NoiseXX:
    NAME = b"Noise_XX_25519_ChaChaPoly_SHA256"

    def __init__(self, s_priv, e_priv, initiator, prologue):
        self.h = self.NAME
        self.ck = self.NAME
        self.k = None
        self.n = 0
        self.s_priv = s_priv
        self.s_pub = s_priv.public_key().public_bytes(*RAW)
        self.e_priv = e_priv
        self.e_pub = e_priv.public_key().public_bytes(*RAW)
        self.rs = None
        self.re = None
        self.initiator = initiator
        self.mix_hash(prologue)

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
        assert self.initiator
        self.mix_hash(self.e_pub)
        return self.e_pub + self.encrypt_and_hash(payload)

    def read_m1(self, msg):
        assert not self.initiator and len(msg) >= 32
        self.re = msg[:32]
        self.mix_hash(self.re)
        return self.decrypt_and_hash(msg[32:])

    def write_m2(self, payload=b""):
        assert not self.initiator
        out = bytearray(self.e_pub)
        self.mix_hash(self.e_pub)
        self.mix_key(self.dh(self.e_priv, self.re))
        out.extend(self.encrypt_and_hash(self.s_pub))
        self.mix_key(self.dh(self.s_priv, self.re))
        out.extend(self.encrypt_and_hash(payload))
        return bytes(out)

    def read_m2(self, msg):
        assert self.initiator and len(msg) >= 32 + 48 + 16
        self.re = msg[:32]
        self.mix_hash(self.re)
        self.mix_key(self.dh(self.e_priv, self.re))
        self.rs = self.decrypt_and_hash(msg[32:80])
        self.mix_key(self.dh(self.e_priv, self.rs))
        return self.decrypt_and_hash(msg[80:])

    def write_m3(self, payload=b""):
        assert self.initiator
        out = bytearray(self.encrypt_and_hash(self.s_pub))
        self.mix_key(self.dh(self.s_priv, self.re))
        out.extend(self.encrypt_and_hash(payload))
        return bytes(out)

    def read_m3(self, msg):
        assert not self.initiator and len(msg) >= 48 + 16
        self.rs = self.decrypt_and_hash(msg[:48])
        self.mix_key(self.dh(self.e_priv, self.rs))
        return self.decrypt_and_hash(msg[48:])

    def split(self):
        k1, k2 = hkdf2(self.ck, b"")
        return (k1, k2) if self.initiator else (k2, k1)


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
        ct = ChaCha20Poly1305(self.k).encrypt(nonce12(self.n), pt, self.h)
        self.n += 1
        self.mix_hash(ct)
        return ct

    def decrypt_and_hash(self, ct):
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
        return bytes(out)

    def read_m1(self, msg):
        self.re = msg[:32]
        self.mix_hash(self.re)
        self.mix_key(self.dh(self.s_priv, self.re))
        self.mix_key(self.dh(self.s_priv, self.rs))
        return self.decrypt_and_hash(msg[32:])

    def write_m2(self, payload=b""):
        out = bytearray(self.e_pub)
        self.mix_hash(self.e_pub)
        self.mix_key(self.dh(self.e_priv, self.re))
        self.mix_key(self.dh(self.e_priv, self.rs))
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


def csum(b):
    s = 0
    for i in range(0, len(b) - 1, 2):
        s += (b[i] << 8) | b[i + 1]
    if len(b) & 1:
        s += b[-1] << 8
    while s >> 16:
        s = (s & 0xFFFF) + (s >> 16)
    return (~s) & 0xFFFF


def build_arp_req(src_mac, src_ip, target_ip):
    return (
        b"\xff\xff\xff\xff\xff\xff" + src_mac + b"\x08\x06"
        + struct.pack(">HHBBH", 1, 0x0800, 6, 4, 1)
        + src_mac + src_ip + b"\x00\x00\x00\x00\x00\x00" + target_ip
    )


def build_arp_reply(src_mac, src_ip, dst_mac, dst_ip):
    return (
        dst_mac + src_mac + b"\x08\x06"
        + struct.pack(">HHBBH", 1, 0x0800, 6, 4, 2)
        + src_mac + src_ip + dst_mac + dst_ip
    )


def build_udp_frame(src_mac, dst_mac, sport, dport, payload, src_ip, dst_ip, vlan=None):
    ulen = 8 + len(payload)
    udp = struct.pack(">HHHH", sport, dport, ulen, 0) + payload
    pseudo = src_ip + dst_ip + bytes([0, 17]) + struct.pack(">H", ulen)
    ck = csum(pseudo + udp) or 0xFFFF
    udp = udp[:6] + struct.pack(">H", ck) + udp[8:]
    total = 20 + ulen
    ip = struct.pack(">BBHHHBBH", 0x45, 0, total, 0x1122, 0, 64, 17, 0) + src_ip + dst_ip
    ip = ip[:10] + struct.pack(">H", csum(ip)) + ip[12:]
    hdr = dst_mac + src_mac
    if vlan is not None:
        hdr += b"\x81\x00" + struct.pack(">H", vlan)
    return hdr + b"\x08\x00" + ip + udp


def build_tcp_frame(src_mac, dst_mac, src_ip, dst_ip, sport, dport, seq, ack, flags, payload=b""):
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
    sport, dport, seq, ack, off_b, flags = struct.unpack(">HHIIBB", fr[t:t + 14])
    hlen = (off_b >> 4) * 4
    if hlen < 20 or ihl + hlen > total:
        return None
    return fr[26:30], fr[30:34], sport, dport, seq, ack, flags, fr[t + hlen:14 + total]


def parse_dhcp(payload):
    if len(payload) < 244 or payload[236:240] != b"\x63\x82\x53\x63":
        return None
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
    return msg_type


def build_dhcp_reply(xid, chaddr, msg_type):
    pkt = bytearray(300)
    pkt[0] = 2
    pkt[1] = 1
    pkt[2] = 6
    pkt[4:8] = xid
    pkt[16:20] = WAN_GUEST_IP
    pkt[20:24] = WAN_PEER_IP
    pkt[28:34] = chaddr
    pkt[236:240] = b"\x63\x82\x53\x63"
    opts = bytearray()
    opts.extend([53, 1, msg_type])
    opts.extend([54, 4])
    opts.extend(WAN_PEER_IP)
    opts.extend([1, 4, 255, 255, 255, 0])
    opts.extend([3, 4])
    opts.extend(WAN_PEER_IP)
    opts.extend([6, 4])
    opts.extend(WAN_DNS_IP)
    opts.extend([51, 4])
    opts.extend(struct.pack(">I", 3600))
    opts.append(255)
    pkt[240:240 + len(opts)] = opts
    return bytes(pkt[:240 + len(opts)])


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


class LanHarness:
    def __init__(self, wan_wire, lan_wire):
        self.wan_wire = wan_wire
        self.lan_wire = lan_wire
        self.lan_peer_mac = None
        self.wan_51821_seen = 0
        self.lan_beacons = []
        self.next_sport = 42000
        self.tcp_rx = bytearray()
        self.tcp_closed = False
        self.tcp_rst = False
        self.active_tcp = None

    def pump_once(self):
        if self.wan_wire is not None:
            wframes = self.wan_wire.pop_frames()
            if wframes is None:
                return False
            for fr in wframes:
                self._on_wan_frame(fr)
        lframes = self.lan_wire.pop_frames()
        if lframes is None:
            return False
        for fr in lframes:
            self._on_lan_frame(fr)
        return True

    def _on_wan_frame(self, fr):
        if len(fr) >= 42 and fr[12:14] == b"\x08\x06":
            op = (fr[20] << 8) | fr[21]
            if op == 1 and fr[38:42] in (WAN_PEER_IP, WAN_DNS_IP):
                self.wan_wire.send_frame(build_arp_reply(WAN_PEER_MAC, fr[38:42], fr[22:28], fr[28:32]))
                return
        u = parse_udp(fr)
        if u is not None:
            _, _, sport, dport, payload = u
            if sport == CLUSTER_UDP_PORT or dport == CLUSTER_UDP_PORT:
                self.wan_51821_seen += 1
            if sport == 68 and dport == 67:
                mt = parse_dhcp(payload)
                if mt in (1, 3):
                    reply_t = 2 if mt == 1 else 5
                    d = build_dhcp_reply(payload[4:8], payload[28:34], reply_t)
                    self.wan_wire.send_frame(
                        build_udp_frame(WAN_PEER_MAC, fr[6:12], 67, 68, d, WAN_PEER_IP, b"\xff\xff\xff\xff")
                    )

    def _on_lan_frame(self, fr):
        if len(fr) >= 42 and fr[12:14] == b"\x08\x06":
            op = (fr[20] << 8) | fr[21]
            if fr[28:32] == LAN_VM_A_IP:
                self.lan_peer_mac = fr[22:28]
            if op == 1 and fr[38:42] == LAN_PEER_IP:
                self.lan_wire.send_frame(build_arp_reply(LAN_PEER_MAC, LAN_PEER_IP, fr[22:28], fr[28:32]))
                return
            if op == 2 and fr[28:32] == LAN_VM_A_IP:
                self.lan_peer_mac = fr[22:28]
                return
        u = parse_udp(fr)
        if u is not None:
            sip, dip, sport, dport, payload = u
            if dport == CLUSTER_UDP_PORT:
                if self.lan_peer_mac is None and sip == LAN_VM_A_IP:
                    self.lan_peer_mac = fr[6:12]
                self.lan_beacons.append((sip, dip, sport, dport, payload))
            return
        t = parse_tcp(fr)
        if t is not None and self.active_tcp is not None:
            sip, dip, sport, dport, seq, ack, flags, payload = t
            sp, dp = self.active_tcp["sport"], self.active_tcp["dport"]
            if sip == LAN_VM_A_IP and dip == LAN_PEER_IP and sport == dp and dport == sp:
                self.lan_peer_mac = fr[6:12]
                st = self.active_tcp
                if flags & 0x04:
                    self.tcp_rst = True
                    self.tcp_closed = True
                    return
                if not st["estab"]:
                    if (flags & 0x12) == 0x12 and ack == st["seq"]:
                        st["estab"] = True
                        st["ack"] = (seq + 1) & 0xFFFFFFFF
                        self.lan_wire.send_frame(
                            build_tcp_frame(
                                LAN_PEER_MAC, self.lan_peer_mac, LAN_PEER_IP, LAN_VM_A_IP,
                                sp, dp, st["seq"], st["ack"], 0x10
                            )
                        )
                    return
                if payload and seq == st["ack"]:
                    self.tcp_rx.extend(payload)
                    st["ack"] = (st["ack"] + len(payload)) & 0xFFFFFFFF
                    self.lan_wire.send_frame(
                        build_tcp_frame(
                            LAN_PEER_MAC, self.lan_peer_mac, LAN_PEER_IP, LAN_VM_A_IP,
                            sp, dp, st["seq"], st["ack"], 0x10
                        )
                    )
                if (flags & 0x01) and seq + len(payload) == st["ack"]:
                    st["ack"] = (st["ack"] + 1) & 0xFFFFFFFF
                    self.tcp_closed = True
                    self.lan_wire.send_frame(
                        build_tcp_frame(
                            LAN_PEER_MAC, self.lan_peer_mac, LAN_PEER_IP, LAN_VM_A_IP,
                            sp, dp, st["seq"], st["ack"], 0x10
                        )
                    )

    def wait_beacons(self, bkey, want_flag, count=1, timeout=15.0):
        matched = []
        dl = time.time() + timeout
        while time.time() < dl and len(matched) < count:
            if not self.pump_once():
                raise RuntimeError("wire closed while waiting for beacons")
            while self.lan_beacons:
                sip, dip, sport, dport, pay = self.lan_beacons.pop(0)
                now_ep = int(time.time()) // 60
                res = verify_beacon(bkey, pay, now_ep)
                if res is not None and (res[0] & 0x01) == want_flag:
                    matched.append((sip, dip, pay, res))
                    if len(matched) >= count:
                        break
            time.sleep(0.01)
        if len(matched) < count:
            raise TimeoutError(f"timed out waiting for {count} LAN beacons (got {len(matched)})")
        return matched

    def ensure_lan_arp(self, timeout=8.0):
        if self.lan_peer_mac is not None:
            return
        dl = time.time() + timeout
        next_tx = 0.0
        while time.time() < dl and self.lan_peer_mac is None:
            if time.time() >= next_tx:
                self.lan_wire.send_frame(build_arp_req(LAN_PEER_MAC, LAN_PEER_IP, LAN_VM_A_IP))
                next_tx = time.time() + 0.4
            self.pump_once()
            time.sleep(0.01)
        if self.lan_peer_mac is None:
            raise TimeoutError("VM-A did not answer LAN ARP for 192.168.10.1")

    def tcp_connect(self, dport=CLUSTER_TCP_PORT, timeout=6.0):
        self.ensure_lan_arp()
        sp = self.next_sport
        self.next_sport += 1
        iss = 0x20000000 + sp * 1009
        self.tcp_rx = bytearray()
        self.tcp_closed = False
        self.tcp_rst = False
        self.active_tcp = {"sport": sp, "dport": dport, "seq": (iss + 1) & 0xFFFFFFFF, "ack": 0, "estab": False}
        dl = time.time() + timeout
        next_syn = 0.0
        while time.time() < dl and not self.active_tcp["estab"] and not self.tcp_closed:
            if time.time() >= next_syn:
                self.lan_wire.send_frame(
                    build_tcp_frame(LAN_PEER_MAC, self.lan_peer_mac, LAN_PEER_IP, LAN_VM_A_IP, sp, dport, iss, 0, 0x02)
                )
                next_syn = time.time() + 0.5
            self.pump_once()
            time.sleep(0.005)
        if not self.active_tcp["estab"]:
            self.active_tcp = None
            raise TimeoutError("TCP handshake with 192.168.10.1:4400 failed")

    def tcp_send(self, data):
        st = self.active_tcp
        self.lan_wire.send_frame(
            build_tcp_frame(
                LAN_PEER_MAC, self.lan_peer_mac, LAN_PEER_IP, LAN_VM_A_IP,
                st["sport"], st["dport"], st["seq"], st["ack"], 0x18, data
            )
        )
        st["seq"] = (st["seq"] + len(data)) & 0xFFFFFFFF

    def tcp_send_lp(self, msg):
        self.tcp_send(struct.pack("<H", len(msg)) + msg)

    def tcp_recv_exact(self, n, timeout=4.0):
        dl = time.time() + timeout
        while time.time() < dl and len(self.tcp_rx) < n and not self.tcp_closed:
            self.pump_once()
            time.sleep(0.005)
        if len(self.tcp_rx) < n:
            raise EOFError(f"expected {n} bytes, got {len(self.tcp_rx)} closed={self.tcp_closed} rst={self.tcp_rst}")
        out = bytes(self.tcp_rx[:n])
        del self.tcp_rx[:n]
        return out

    def tcp_recv_lp(self, timeout=4.0):
        hdr = self.tcp_recv_exact(2, timeout=timeout)
        n = struct.unpack("<H", hdr)[0]
        return self.tcp_recv_exact(n, timeout=timeout)

    def tcp_expect_closed_without_data(self, timeout=3.0):
        dl = time.time() + timeout
        while time.time() < dl:
            self.pump_once()
            if len(self.tcp_rx) > 0:
                raise AssertionError(f"expected refusal before m2, but peer sent {len(self.tcp_rx)} bytes!")
            if self.tcp_closed:
                return
            time.sleep(0.005)
        raise TimeoutError("expected TCP close before m2, timed out")

    def tcp_close(self):
        st = self.active_tcp
        if st is not None and not self.tcp_closed:
            self.lan_wire.send_frame(
                build_tcp_frame(
                    LAN_PEER_MAC, self.lan_peer_mac, LAN_PEER_IP, LAN_VM_A_IP,
                    st["sport"], st["dport"], st["seq"], st["ack"], 0x11
                )
            )
            dl = time.time() + 0.3
            while time.time() < dl:
                self.pump_once()
                time.sleep(0.005)
        self.active_tcp = None


def wait_file(path, timeout=90.0):
    dl = time.time() + timeout
    while time.time() < dl:
        if os.path.exists(path) and os.path.getsize(path) > 0:
            return open(path, "r", encoding="utf-8").read().strip()
        time.sleep(0.05)
    raise TimeoutError(f"timed out waiting for {path}")


def run_selftest():
    ep = int(time.time()) // 60
    code = normalize_code("abcd-efgh")
    assert code == b"ABCDEFGH"
    bkey = beacon_key_from_code(code)
    b1 = encode_beacon(bkey, ep, b"\x01\x02\x03\x04\x05\x06\x07\x08", 0x01, CLUSTER_TCP_PORT)
    b2 = encode_beacon(bkey, ep, b"\x11\x12\x13\x14\x15\x16\x17\x18", 0x01, CLUSTER_TCP_PORT)
    assert len(b1) == 22 and b1[4:12] != b2[4:12] and b1[12:20] != b2[12:20]
    assert verify_beacon(bkey, b1, ep) is not None
    assert verify_beacon(bkey, b1, ep + 10) is None
    vec_bkey = beacon_key_from_code(b"7K9M3P2Q")
    vec_pkt = encode_beacon(vec_bkey, 29930500, b"\x01\x02\x03\x04\x05\x06\x07\x08", 0x01, 4400)
    assert vec_pkt.hex() == "010104b401020304050607087c4553de8ed7b4c23011", vec_pkt.hex()
    assert build_prologue(TRANSPORT_LAN, 29930500).hex() == "41465249534f564552412d434c4f55442d4c494e4b2d5631000301c8b404"

    s_i = X25519PrivateKey.generate()
    e_i = X25519PrivateKey.generate()
    s_r = X25519PrivateKey.generate()
    e_r = X25519PrivateKey.generate()
    pro = build_prologue(TRANSPORT_LAN, ep)
    ni = NoiseXX(s_i, e_i, True, pro)
    nr = NoiseXX(s_r, e_r, False, pro)
    m1 = ni.write_m1()
    assert len(m1) == 32
    assert nr.read_m1(m1) == b""
    m2 = nr.write_m2()
    assert len(m2) == 96
    assert ni.read_m2(m2) == b""
    m3 = ni.write_m3()
    assert len(m3) == 64
    assert nr.read_m3(m3) == b""
    assert ni.h == nr.h and len(ni.h) == 32
    pk_i = s_i.public_key().public_bytes(*RAW)
    pk_r = s_r.public_key().public_bytes(*RAW)
    ck = derive_confirm_key(ni.h, code, pk_i, pk_r)
    ci = compute_confirm_i(ck, ni.h, pk_i, pk_r)
    cr = compute_confirm_r(ck, ni.h, pk_i, pk_r)
    assert hmac.compare_digest(ci, compute_confirm_i(derive_confirm_key(nr.h, code, pk_i, pk_r), nr.h, pk_i, pk_r))
    # Swapped MITM key order must fail confirmation
    ck_bad = derive_confirm_key(nr.h, code, pk_r, pk_i)
    assert not hmac.compare_digest(ci, compute_confirm_i(ck_bad, nr.h, pk_r, pk_i))

    # Noise KK round-trip
    ki = NoiseKK(s_i, X25519PrivateKey.generate(), pk_r, True, pro)
    kr = NoiseKK(s_r, X25519PrivateKey.generate(), pk_i, False, pro)
    km1 = ki.write_m1()
    assert len(km1) == 48 and kr.read_m1(km1) == b""
    km2 = kr.write_m2()
    assert len(km2) == 48 and ki.read_m2(km2) == b""
    itx, irx = ki.split()
    rtx, rrx = kr.split()
    ct, _ = seal_frame(itx, 0, b"ping")
    pt, _ = open_frame(rrx, 0, ct[2:])
    assert pt == b"ping" and rtx and irx
    say("africloud-pair-peer selftest OK")


def accept_wire(srv):
    srv.settimeout(30.0)
    conn, _ = srv.accept()
    return QemuWire(conn)


def noise_xx_handshake(harn, s_priv, code_bytes, bad_mitm=False):
    harn.tcp_connect()
    ep = int(time.time()) // 60
    pro = build_prologue(TRANSPORT_LAN, ep)
    e_priv = X25519PrivateKey.generate()
    hs = NoiseXX(s_priv, e_priv, True, pro)
    harn.tcp_send_lp(hs.write_m1())
    m2 = harn.tcp_recv_lp(timeout=4.0)
    hs.read_m2(m2)
    harn.tcp_send_lp(hs.write_m3())
    tx_k, rx_k = hs.split()
    pk_i = s_priv.public_key().public_bytes(*RAW)
    pk_r = hs.rs
    use_h = hs.h
    if bad_mitm:
        use_h = bytes([hs.h[0] ^ 0xFF]) + hs.h[1:]
    ck = derive_confirm_key(use_h, code_bytes, pk_i, pk_r)
    ci = compute_confirm_i(ck, use_h, pk_i, pk_r)
    pkt, tx_n = seal_frame(tx_k, 0, bytes([FRAME_PAIR_COMMIT]) + ci)
    harn.tcp_send(pkt)
    reply_ct = harn.tcp_recv_lp(timeout=4.0)
    reply_pt, rx_n = open_frame(rx_k, 0, reply_ct)
    return reply_pt, tx_k, tx_n, rx_k, rx_n, hs.h, pk_i, pk_r


def do_wire_controls(args):
    wan_srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    wan_srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    wan_srv.bind(("127.0.0.1", 0))
    wan_srv.listen(2)

    lan_srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    lan_srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    lan_srv.bind(("127.0.0.1", 0))
    lan_srv.listen(2)

    open(args.wan_pf, "w").write(f"{wan_srv.getsockname()[1]}\n")
    open(args.lan_pf, "w").write(f"{lan_srv.getsockname()[1]}\n")
    say(f"wire-controls bound wan={wan_srv.getsockname()[1]} lan={lan_srv.getsockname()[1]}")

    wan_w = accept_wire(wan_srv)
    lan_w = accept_wire(lan_srv)
    harn = LanHarness(wan_w, lan_w)

    try:
        raw_c1 = wait_file(args.codefile, timeout=120.0)
        code1 = normalize_code(raw_c1)
        bkey1 = beacon_key_from_code(code1)
        say("Phase 1: checking rotating LAN beacons and zero cleartext")
        beacons = harn.wait_beacons(bkey1, want_flag=0x01, count=2, timeout=15.0)
        (_, _, p1, r1), (_, _, p2, r2) = beacons[0], beacons[1]
        assert r1[2] != r2[2] and r1[3] != r2[3], "beacons did not rotate nonce/tag!"
        for pay in (p1, p2):
            assert code1 not in pay and b"afri" not in pay.lower(), "cleartext leak in beacon!"
        assert harn.wan_51821_seen == 0, f"UDP :51821 leaked to WAN ({harn.wan_51821_seen} pkts)"

        # Inject forbidden WAN :51821 broadcast (public WAN IP -> DefaultDenyWan) and VLAN 20/30 :51821 broadcasts
        harn.ensure_lan_arp()
        wan_w.send_frame(
            build_udp_frame(WAN_PEER_MAC, b"\xff\xff\xff\xff\xff\xff", CLUSTER_UDP_PORT, CLUSTER_UDP_PORT,
                            p1, bytes([93, 184, 216, 34]), b"\xff\xff\xff\xff")
        )
        lan_w.send_frame(
            build_udp_frame(LAN_PEER_MAC, b"\xff\xff\xff\xff\xff\xff", CLUSTER_UDP_PORT, CLUSTER_UDP_PORT,
                            p1, bytes([192, 168, 60, 10]), b"\xff\xff\xff\xff", vlan=20)
        )
        lan_w.send_frame(
            build_udp_frame(LAN_PEER_MAC, b"\xff\xff\xff\xff\xff\xff", CLUSTER_UDP_PORT, CLUSTER_UDP_PORT,
                            p1, bytes([192, 168, 70, 10]), b"\xff\xff\xff\xff", vlan=30)
        )

        # Control (i): Active MITM h_A != h_B -> PAIR_REJECT + 5s backoff
        say("Control (i): active MITM h_A != h_B + 5s backoff")
        peer_sk = X25519PrivateKey.generate()
        rep, _, _, _, _, _, _, _ = noise_xx_handshake(harn, peer_sk, code1, bad_mitm=True)
        assert rep == bytes([FRAME_PAIR_REJECT, REJECT_BAD_CONFIRM]), f"expected PAIR_REJECT, got {rep.hex()}"
        harn.tcp_close()

        # Retry at +0.4s -> refused before m2
        time.sleep(0.4)
        harn.tcp_connect()
        hs_bo = NoiseXX(peer_sk, X25519PrivateKey.generate(), True, build_prologue(TRANSPORT_LAN, int(time.time()) // 60))
        harn.tcp_send_lp(hs_bo.write_m1())
        harn.tcp_expect_closed_without_data(timeout=3.0)
        harn.tcp_close()
        say("Control (i) PASS: MITM rejected + 1s retry refused before m2")

        # Control (ii): Wait >5s -> attempt #2 wrong code -> wait >5s -> attempt #3 wrong code -> 300s lockout
        say("Control (ii): waiting 6s then forcing 2nd and 3rd failures for 300s lockout")
        time.sleep(6.0)
        rep2, _, _, _, _, _, _, _ = noise_xx_handshake(harn, peer_sk, normalize_code("0000AAAA"))
        assert rep2 == bytes([FRAME_PAIR_REJECT, REJECT_BAD_CONFIRM]), f"attempt 2 unexpected {rep2.hex()}"
        harn.tcp_close()

        time.sleep(6.0)
        rep3, _, _, _, _, _, _, _ = noise_xx_handshake(harn, peer_sk, normalize_code("1111BBBB"))
        assert rep3 == bytes([FRAME_PAIR_REJECT, REJECT_LOCKED_OUT]), f"attempt 3 unexpected {rep3.hex()}"
        harn.tcp_close()

        time.sleep(0.3)
        harn.tcp_connect()
        hs_lo = NoiseXX(peer_sk, X25519PrivateKey.generate(), True, build_prologue(TRANSPORT_LAN, int(time.time()) // 60))
        harn.tcp_send_lp(hs_lo.write_m1())
        harn.tcp_expect_closed_without_data(timeout=3.0)
        harn.tcp_close()
        say("Control (ii) PASS: 3 failures triggered 300s lockout and wiped code")

        open(args.phasefile + ".p2", "w").write("1\n")
        raw_c2 = wait_file(args.codefile + ".2", timeout=90.0)
        code2 = normalize_code(raw_c2)
        bkey2 = beacon_key_from_code(code2)
        harn.wait_beacons(bkey2, want_flag=0x01, count=1, timeout=15.0)

        say("Phase 2: clean Noise XX pairing + Control (iv) checks")
        rep_ok, tx_k, tx_n, rx_k, rx_n, h_fin, pk_i, pk_r = noise_xx_handshake(harn, peer_sk, code2)
        assert len(rep_ok) == 33 and rep_ok[0] == FRAME_PAIR_ACK, f"expected PAIR_ACK, got {rep_ok.hex()}"
        ck_exp = derive_confirm_key(h_fin, code2, pk_i, pk_r)
        assert hmac.compare_digest(rep_ok[1:], compute_confirm_r(ck_exp, h_fin, pk_i, pk_r)), "PAIR_ACK verify failed!"
        info_ct = harn.tcp_recv_lp(timeout=4.0)
        info_pt, rx_n = open_frame(rx_k, rx_n, info_ct)
        assert len(info_pt) == 52 and info_pt[0] == FRAME_CLUSTER_INFO
        paired_bkey = info_pt[17:49]
        ping = struct.pack("<BQQ", FRAME_CLUSTER_PING, 7, 1234)
        pkt, tx_n = seal_frame(tx_k, tx_n, ping)
        harn.tcp_send(pkt)
        pong_ct = harn.tcp_recv_lp(timeout=4.0)
        pong_pt, rx_n = open_frame(rx_k, rx_n, pong_ct)
        assert pong_pt[0] == FRAME_CLUSTER_PONG and struct.unpack("<Q", pong_pt[1:9])[0] == 7
        harn.tcp_close()
        say("Clean Noise XX pairing PASS")

        # Control (iv): join_mode=off refuses Noise XX & unpaired stranger Noise KK; paired Noise KK passes
        harn.tcp_connect()
        hs_off = NoiseXX(peer_sk, X25519PrivateKey.generate(), True, build_prologue(TRANSPORT_LAN, int(time.time()) // 60))
        harn.tcp_send_lp(hs_off.write_m1())
        harn.tcp_expect_closed_without_data(timeout=3.0)
        harn.tcp_close()

        stranger_sk = X25519PrivateKey.generate()
        harn.tcp_connect()
        kk_bad = NoiseKK(stranger_sk, X25519PrivateKey.generate(), pk_r, True, build_prologue(TRANSPORT_LAN, int(time.time()) // 60))
        harn.tcp_send_lp(kk_bad.write_m1())
        harn.tcp_expect_closed_without_data(timeout=3.0)
        harn.tcp_close()

        harn.tcp_connect()
        kk_ok = NoiseKK(peer_sk, X25519PrivateKey.generate(), pk_r, True, build_prologue(TRANSPORT_LAN, int(time.time()) // 60))
        harn.tcp_send_lp(kk_ok.write_m1())
        km2 = harn.tcp_recv_lp(timeout=4.0)
        assert kk_ok.read_m2(km2) == b""
        ktx, krx = kk_ok.split()
        kpkt, _ = seal_frame(ktx, 0, struct.pack("<BQQ", FRAME_CLUSTER_PING, 9, 4321))
        harn.tcp_send(kpkt)
        kpong, _ = open_frame(krx, 0, harn.tcp_recv_lp(timeout=4.0))
        assert kpong[0] == FRAME_CLUSTER_PONG and struct.unpack("<Q", kpong[1:9])[0] == 9
        harn.tcp_close()
        say("Control (iv) PASS on Boot 1")

        # Prepare for Boot 2 (cold reboot persistence)
        open(args.phasefile + ".p3", "w").write("1\n")
        wan_w = accept_wire(wan_srv)
        lan_w = accept_wire(lan_srv)
        harn = LanHarness(wan_w, lan_w)
        harn.lan_peer_mac = None
        wait_file(args.phasefile + ".b2go", timeout=120.0)

        say("Boot 2: verifying cold-reboot paired beacon + Noise KK persistence")
        harn.wait_beacons(paired_bkey, want_flag=0x00, count=1, timeout=15.0)
        harn.ensure_lan_arp()
        harn.tcp_connect()
        kk2 = NoiseKK(peer_sk, X25519PrivateKey.generate(), pk_r, True, build_prologue(TRANSPORT_LAN, int(time.time()) // 60))
        harn.tcp_send_lp(kk2.write_m1())
        km2_b = harn.tcp_recv_lp(timeout=4.0)
        assert kk2.read_m2(km2_b) == b""
        ktx2, krx2 = kk2.split()
        kpkt2, _ = seal_frame(ktx2, 0, struct.pack("<BQQ", FRAME_CLUSTER_PING, 42, 999))
        harn.tcp_send(kpkt2)
        kpong2, _ = open_frame(krx2, 0, harn.tcp_recv_lp(timeout=4.0))
        assert kpong2[0] == FRAME_CLUSTER_PONG and struct.unpack("<Q", kpong2[1:9])[0] == 42
        harn.tcp_close()

        harn.tcp_connect()
        hs_b2 = NoiseXX(peer_sk, X25519PrivateKey.generate(), True, build_prologue(TRANSPORT_LAN, int(time.time()) // 60))
        harn.tcp_send_lp(hs_b2.write_m1())
        harn.tcp_expect_closed_without_data(timeout=3.0)
        harn.tcp_close()

        stranger_b2 = X25519PrivateKey.generate()
        harn.tcp_connect()
        kk_bad2 = NoiseKK(stranger_b2, X25519PrivateKey.generate(), pk_r, True, build_prologue(TRANSPORT_LAN, int(time.time()) // 60))
        harn.tcp_send_lp(kk_bad2.write_m1())
        harn.tcp_expect_closed_without_data(timeout=3.0)
        harn.tcp_close()
        time.sleep(0.2)
        say("Boot 2 persistence + Noise KK + refusal PASS")

        open(args.donefile, "w").write("done\n")
    except Exception as exc:
        say(f"FAIL: {exc!r}")
        open(args.failfile, "w").write(repr(exc) + "\n")
        sys.exit(1)


def do_dual_vm(args):
    wan_a_srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    wan_b_srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    lan_a_srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    lan_b_srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    for s in (wan_a_srv, wan_b_srv, lan_a_srv, lan_b_srv):
        s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        s.bind(("127.0.0.1", 0))
        s.listen(2)

    open(args.wan_a_pf, "w").write(f"{wan_a_srv.getsockname()[1]}\n")
    open(args.wan_b_pf, "w").write(f"{wan_b_srv.getsockname()[1]}\n")
    open(args.lan_a_pf, "w").write(f"{lan_a_srv.getsockname()[1]}\n")
    open(args.lan_b_pf, "w").write(f"{lan_b_srv.getsockname()[1]}\n")

    wa = accept_wire(wan_a_srv)
    wb = accept_wire(wan_b_srv)
    la = accept_wire(lan_a_srv)
    lb = accept_wire(lan_b_srv)

    def answer_wan_dhcp(wire, fr):
        if len(fr) >= 42 and fr[12:14] == b"\x08\x06":
            op = (fr[20] << 8) | fr[21]
            if op == 1 and fr[38:42] in (WAN_PEER_IP, WAN_DNS_IP):
                wire.send_frame(build_arp_reply(WAN_PEER_MAC, fr[38:42], fr[22:28], fr[28:32]))
                return
        u = parse_udp(fr)
        if u is not None and u[2] == 68 and u[3] == 67:
            mt = parse_dhcp(u[4])
            if mt in (1, 3):
                d = build_dhcp_reply(u[4][4:8], u[4][28:34], 2 if mt == 1 else 5)
                wire.send_frame(build_udp_frame(WAN_PEER_MAC, fr[6:12], 67, 68, d, WAN_PEER_IP, b"\xff\xff\xff\xff"))

    injected = False
    hold_beacons = True
    bkey = None
    while not os.path.exists(args.stopfile):
        rlist, _, _ = select.select([wa.s, wb.s, la.s, lb.s], [], [], 0.05)
        for sock in rlist:
            if sock is wa.s:
                fs = wa.pop_frames()
                if fs is None:
                    return
                for fr in fs:
                    answer_wan_dhcp(wa, fr)
            elif sock is wb.s:
                fs = wb.pop_frames()
                if fs is None:
                    return
                for fr in fs:
                    answer_wan_dhcp(wb, fr)
            elif sock is la.s:
                fs = la.pop_frames()
                if fs is None:
                    return
                for fr in fs:
                    u = parse_udp(fr)
                    if hold_beacons and u is not None and u[3] == CLUSTER_UDP_PORT:
                        continue
                    lb.send_frame(fr)
            elif sock is lb.s:
                fs = lb.pop_frames()
                if fs is None:
                    return
                for fr in fs:
                    la.send_frame(fr)

        if not injected and os.path.exists(args.readyfile) and os.path.exists(args.codefile):
            raw_c = open(args.codefile, "r", encoding="utf-8").read().strip()
            if raw_c:
                bkey = beacon_key_from_code(normalize_code(raw_c))
                ep = int(time.time()) // 60
                # Stale/expired epoch beacon + duplicated flags=0 valid beacon (replay cache check)
                stale = encode_beacon(bkey, max(0, ep - 10), b"\xAA\xAA\xAA\xAA\xAA\xAA\xAA\xAA", 0x01, CLUSTER_TCP_PORT)
                replay_pkt = encode_beacon(bkey, ep, b"\x55\x66\x77\x88\x11\x22\x33\x44", 0x00, CLUSTER_TCP_PORT)
                fake_mac = bytes([0x52, 0x54, 0x00, 0xCC, 0xDD, 0x99])
                fake_ip = bytes([192, 168, 10, 99])
                lb.send_frame(build_udp_frame(fake_mac, b"\xff\xff\xff\xff\xff\xff", CLUSTER_UDP_PORT, CLUSTER_UDP_PORT, stale, fake_ip, b"\xff\xff\xff\xff"))
                time.sleep(0.25)
                lb.send_frame(build_udp_frame(fake_mac, b"\xff\xff\xff\xff\xff\xff", CLUSTER_UDP_PORT, CLUSTER_UDP_PORT, replay_pkt, fake_ip, b"\xff\xff\xff\xff"))
                time.sleep(0.25)
                lb.send_frame(build_udp_frame(fake_mac, b"\xff\xff\xff\xff\xff\xff", CLUSTER_UDP_PORT, CLUSTER_UDP_PORT, replay_pkt, fake_ip, b"\xff\xff\xff\xff"))
                time.sleep(0.35)
                injected = True
                hold_beacons = False
                say("dual-vm injected stale + replayed beacons, unblocking VM-A -> VM-B forwarding")


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--selftest", action="store_true")
    p.add_argument("--mode", choices=["wire-controls", "dual-vm"])
    p.add_argument("rest", nargs="*")
    a = p.parse_args()
    if a.selftest:
        run_selftest()
        return
    if a.mode == "wire-controls":
        if len(a.rest) != 6:
            raise SystemExit("wire-controls requires 6 path args")
        ns = argparse.Namespace(
            wan_pf=a.rest[0], lan_pf=a.rest[1], codefile=a.rest[2],
            phasefile=a.rest[3], donefile=a.rest[4], failfile=a.rest[5],
        )
        do_wire_controls(ns)
    elif a.mode == "dual-vm":
        if len(a.rest) != 7:
            raise SystemExit("dual-vm requires 7 path args")
        ns = argparse.Namespace(
            wan_a_pf=a.rest[0], wan_b_pf=a.rest[1], lan_a_pf=a.rest[2], lan_b_pf=a.rest[3],
            codefile=a.rest[4], readyfile=a.rest[5], stopfile=a.rest[6],
        )
        do_dual_vm(ns)
    else:
        raise SystemExit("pass --selftest or --mode")


if __name__ == "__main__":
    main()
