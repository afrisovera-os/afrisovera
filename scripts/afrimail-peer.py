#!/usr/bin/env python3
"""Deterministic Ethernet/DHCP/ARP/DNS(MX+A)/TCP/TLS1.3/SMTP/STARTTLS/SMTPS/IMAPS peer
over QEMU -netdev socket for scripts/pc-afrimail-test.sh.

Modes:
  --selftest
  --mode main       <portfile> <gofile> <donefile> <failfile> <cert_pem> <dkim_pub_pem>
  --mode persist    <portfile> <gofile> <donefile> <failfile> <cert_pem> <dkim_pub_pem>
  --mode fill75     <portfile> <gofile> <donefile> <failfile> <cert_pem>
  --mode relay      <portfile> <gofile> <donefile> <failfile> <cert_pem> <key_pem> <dkim_pub_pem>
  --mode unsetclock <portfile> <gofile> <donefile> <failfile> <cert_pem>
  --mode trial      <portfile> <gofile> <donefile> <failfile> <cert_pem>
"""
import argparse
import base64
import hashlib
import os
import re
import socket
import ssl
import struct
import subprocess
import sys
import tempfile
import time
import traceback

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


def dns_encode_name(name):
    out = bytearray()
    for lbl in name.strip(".").split("."):
        b = lbl.encode("ascii")
        out.append(len(b))
        out.extend(b)
    out.append(0)
    return bytes(out)


def dns_parse_qname(pkt, off):
    labels = []
    while off < len(pkt):
        ln = pkt[off]
        off += 1
        if ln == 0:
            break
        labels.append(pkt[off:off + ln].decode("ascii", errors="replace"))
        off += ln
    return ".".join(labels), off


def maybe_answer_dns(wire, guest_mac, src_ip, dst_ip, sport, payload):
    if len(payload) < 17:
        return False
    tid = payload[:2]
    qname, qoff = dns_parse_qname(payload, 12)
    if qoff + 4 > len(payload):
        return False
    qtype, qclass = struct.unpack(">HH", payload[qoff:qoff + 4])
    if qclass != 1:
        return False
    qsec = payload[12:qoff + 4]
    if qtype == 15 and qname.lower() == "remote.test":
        mx_wire = dns_encode_name("mx.remote.test")
        rdata = struct.pack(">H", 10) + mx_wire
        hdr = tid + struct.pack(">HHHHH", 0x8180, 1, 1, 0, 0)
        ans = b"\xc0\x0c" + struct.pack(">HHIH", 15, 1, 300, len(rdata)) + rdata
        wire.send_frame(build_udp_frame(guest_mac, 53, sport, hdr + qsec + ans, src_ip=dst_ip, dst_ip=src_ip))
        say(f"DNS MX reply: {qname} -> 10 mx.remote.test")
        return True
    if qtype == 1 and qname.lower() == "mx.remote.test":
        hdr = tid + struct.pack(">HHHHH", 0x8180, 1, 1, 0, 0)
        ans = b"\xc0\x0c" + struct.pack(">HHIH", 1, 1, 300, 4) + PEER_IP
        wire.send_frame(build_udp_frame(guest_mac, 53, sport, hdr + qsec + ans, src_ip=dst_ip, dst_ip=src_ip))
        say(f"DNS A reply: {qname} -> 10.0.2.2")
        return True
    return False


def maybe_answer_boot(wire, fr, guest_mac_box, handle_dns=False):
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
            wire.send_frame(build_arp_reply(sha, tpa, our_ip=tpa))
            return True
    u = parse_udp(fr)
    if u is not None:
        src_ip, dst_ip, sport, dport, payload = u
        if dport == 53 and handle_dns and guest_mac_box[0] is not None:
            if maybe_answer_dns(wire, guest_mac_box[0], src_ip, dst_ip, sport, payload):
                return True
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
                opts = (
                    bytes([53, 1, reply_type, 54, 4])
                    + PEER_IP
                    + bytes([51, 4, 0, 1, 81, 128, 1, 4, 255, 255, 255, 0, 3, 4])
                    + PEER_IP
                    + bytes([6, 4])
                    + DNS_IP
                    + bytes([255])
                )
                wire.send_frame(build_udp_frame(chaddr, 67, 68, bytes(bootp) + opts, src_ip=PEER_IP, dst_ip=GUEST_IP))
                return True
    return False


class MockMxServer:
    """Handles one inbound TCP connection from guest `SYS_TCP_DIAL` on `10.0.2.2:25`."""
    def __init__(self, wire, guest_mac, srv_ctx):
        self.wire = wire
        self.guest_mac = guest_mac
        self.srv_ctx = srv_ctx
        self.sport = 25
        self.dport = None
        self.seq = 0x7000_0000
        self.ack = 0
        self.rx_plain = bytearray()
        self.tls = None
        self.in_bio = None
        self.out_bio = None
        self.tls_ready = False
        self.stage = "init"
        self.rcpt = None
        self.relayed_msgs = []
        self.in_data = False
        self.data_buf = bytearray()

    def _send_raw(self, data):
        off = 0
        while off < len(data):
            chunk = data[off:off + 1024]
            self.wire.send_frame(build_tcp_frame(self.guest_mac, self.sport, self.dport, self.seq, self.ack, 0x18, chunk))
            self.seq = (self.seq + len(chunk)) & 0xFFFFFFFF
            off += len(chunk)

    def _send_app(self, data):
        if self.tls is not None:
            self.tls.write(data)
            out = self.out_bio.read()
            if out:
                self._send_raw(out)
        else:
            self._send_raw(data)

    def feed(self, fr):
        t = parse_tcp(fr)
        if not t or t[2] != 25:
            return False
        _, gsport, _, gseq, _, flags, _, payload = t
        if (flags & 0x02) and self.dport is None:
            self.dport = gsport
            self.ack = (gseq + 1) & 0xFFFFFFFF
            self.wire.send_frame(build_tcp_frame(self.guest_mac, self.sport, self.dport, self.seq, self.ack, 0x12))
            self.seq = (self.seq + 1) & 0xFFFFFFFF
            self.stage = "syn_sent"
            return True
        if self.dport != gsport:
            return False
        if (flags & 0x10) and self.stage == "syn_sent" and not payload:
            self.stage = "open"
            self._send_app(b"220 mx.remote.test ESMTP MockMX\r\n")
            return True
        if payload:
            if gseq == self.ack:
                self.ack = (self.ack + len(payload)) & 0xFFFFFFFF
                self.wire.send_frame(build_tcp_frame(self.guest_mac, self.sport, self.dport, self.seq, self.ack, 0x10))
                if self.tls is not None:
                    self.in_bio.write(payload)
                    self._pump_tls()
                else:
                    self.rx_plain.extend(payload)
                    self._process_smtp()
            else:
                self.wire.send_frame(build_tcp_frame(self.guest_mac, self.sport, self.dport, self.seq, self.ack, 0x10))
        if flags & 0x01:
            self.ack = (self.ack + 1) & 0xFFFFFFFF
            self.wire.send_frame(build_tcp_frame(self.guest_mac, self.sport, self.dport, self.seq, self.ack, 0x11))
            self.dport = None
        return True

    def _pump_tls(self):
        if not self.tls_ready:
            try:
                self.tls.do_handshake()
                self.tls_ready = True
                say("MockMX TLS 1.3 handshake complete (%s)" % self.tls.version())
            except ssl.SSLWantReadError:
                pass
            out = self.out_bio.read()
            if out:
                self._send_raw(out)
        if self.tls_ready:
            while True:
                try:
                    dec = self.tls.read(8192)
                    if dec:
                        self.rx_plain.extend(dec)
                    else:
                        break
                except ssl.SSLWantReadError:
                    break
            self._process_smtp()

    def _process_smtp(self):
        while True:
            if self.in_data:
                idx = self.rx_plain.find(b"\r\n.\r\n")
                if idx < 0:
                    return
                raw = bytes(self.rx_plain[:idx]) + b"\r\n"
                del self.rx_plain[:idx + 5]
                self.in_data = False
                # Dot-unstuff
                lines = raw.split(b"\r\n")
                unstuffed = b"\r\n".join(ln[1:] if ln.startswith(b"..") else ln for ln in lines)
                self.relayed_msgs.append((self.rcpt, unstuffed))
                say(f"MockMX received relayed mail ({len(unstuffed)} bytes)")
                self._send_app(b"250 2.0.0 Relayed OK\r\n")
                continue
            idx = self.rx_plain.find(b"\r\n")
            if idx < 0:
                return
            line = bytes(self.rx_plain[:idx])
            del self.rx_plain[:idx + 2]
            up = line.upper()
            if up.startswith(b"EHLO "):
                if self.tls is None and self.srv_ctx is not None:
                    self._send_app(b"250-mx.remote.test\r\n250 STARTTLS\r\n")
                else:
                    self._send_app(b"250 mx.remote.test\r\n")
            elif up == b"STARTTLS" and self.tls is None and self.srv_ctx is not None:
                self._send_app(b"220 2.0.0 Go ahead\r\n")
                self.in_bio = ssl.MemoryBIO()
                self.out_bio = ssl.MemoryBIO()
                self.tls = self.srv_ctx.wrap_bio(self.in_bio, self.out_bio, server_side=True)
                self.tls_ready = False
                self._pump_tls()
                return
            elif up.startswith(b"MAIL FROM:"):
                self._send_app(b"250 2.1.0 Ok\r\n")
            elif up.startswith(b"RCPT TO:"):
                self.rcpt = line
                self._send_app(b"250 2.1.5 Ok\r\n")
            elif up == b"DATA":
                self.in_data = True
                self.data_buf.clear()
                self._send_app(b"354 End with CRLF.CRLF\r\n")
            elif up == b"QUIT":
                self._send_app(b"221 2.0.0 Bye\r\n")
            else:
                self._send_app(b"250 Ok\r\n")


class TcpConn:
    def __init__(self, wire, guest_mac, sport, dport, bg_handler=None):
        self.wire = wire
        self.guest_mac = guest_mac
        self.sport = sport
        self.dport = dport
        self.bg_handler = bg_handler
        self.seq = 0x4100_0000 + ((sport & 0xFFFF) << 4)
        self.guest_ack = self.seq
        self.guest_win = 4096
        self.ack = 0
        self.rx = bytearray()
        self.peer_fin = False
        self.peer_rst = False

    def _dispatch_frame(self, fr):
        if maybe_answer_boot(self.wire, fr, [self.guest_mac], handle_dns=(self.bg_handler is not None)):
            return True
        if self.bg_handler is not None and self.bg_handler.feed(fr):
            return True
        return False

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
            if self._dispatch_frame(fr):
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
        raise TimeoutError(f"SYN/ACK timeout sport={self.sport} dport={self.dport}")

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
        if not self._dispatch_frame(fr):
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
                        raise TimeoutError("TCP send window timeout")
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
                if not self._dispatch_frame(fr):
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
            if not self._dispatch_frame(fr):
                self.feed(fr)
        raise TimeoutError("TCP recv timeout")

    def close(self):
        if not self.peer_fin and not self.peer_rst:
            self.wire.send_frame(build_tcp_frame(self.guest_mac, self.sport, self.dport, self.seq, self.ack, 0x11))
            self.seq = (self.seq + 1) & 0xFFFFFFFF


class MailClient:
    """Line/literal reader over either plain TcpConn or upgraded TLS 1.3."""
    def __init__(self, tcp_conn, ctx=None, server_hostname="afrisovera.local"):
        self.tcp = tcp_conn
        self.ctx = ctx
        self.server_hostname = server_hostname
        self.tls = None
        self.in_bio = None
        self.out_bio = None
        self.buf = bytearray()

    def upgrade_tls(self, timeout=10.0):
        self.in_bio = ssl.MemoryBIO()
        self.out_bio = ssl.MemoryBIO()
        self.tls = self.ctx.wrap_bio(self.in_bio, self.out_bio, server_hostname=self.server_hostname)
        if self.buf:
            self.in_bio.write(bytes(self.buf))
            self.buf.clear()
        deadline = time.time() + timeout
        while time.time() < deadline:
            try:
                self.tls.do_handshake()
                out = self.out_bio.read()
                if out:
                    self.tcp.send(out)
                return
            except ssl.SSLWantReadError:
                out = self.out_bio.read()
                if out:
                    self.tcp.send(out)
                chunk = self.tcp.recv_some(timeout=max(0.2, deadline - time.time()))
                if not chunk:
                    raise ssl.SSLError("EOF during TLS handshake")
                self.in_bio.write(chunk)
        raise TimeoutError("TLS handshake timeout")

    def send(self, data):
        if self.tls is None:
            self.tcp.send(data)
            return
        off = 0
        while off < len(data):
            if self.tcp.peer_fin or self.tcp.peer_rst:
                break
            chunk = data[off:off + 4096]
            n = self.tls.write(chunk)
            out = self.out_bio.read()
            if out:
                self.tcp.send(out)
            off += n

    def _fill(self, deadline):
        if self.tls is None:
            chunk = self.tcp.recv_some(timeout=max(0.2, deadline - time.time()))
            if not chunk:
                return False
            self.buf.extend(chunk)
            return True
        try:
            dec = self.tls.read(16384)
            if dec:
                self.buf.extend(dec)
                return True
            return False
        except ssl.SSLWantReadError:
            chunk = self.tcp.recv_some(timeout=max(0.2, deadline - time.time()))
            if not chunk:
                return False
            self.in_bio.write(chunk)
            return True

    def readline(self, timeout=12.0):
        deadline = time.time() + timeout
        while time.time() < deadline:
            idx = self.buf.find(b"\r\n")
            if idx >= 0:
                line = bytes(self.buf[:idx + 2])
                del self.buf[:idx + 2]
                return line
            if not self._fill(deadline):
                if self.buf:
                    rem = bytes(self.buf)
                    self.buf.clear()
                    return rem
                return b""
        raise TimeoutError(f"readline timeout (buf={bytes(self.buf[:120])!r})")

    def read_exact(self, n, timeout=15.0):
        deadline = time.time() + timeout
        while len(self.buf) < n and time.time() < deadline:
            if not self._fill(deadline):
                break
        if len(self.buf) < n:
            raise EOFError(f"short read {len(self.buf)} < {n}")
        out = bytes(self.buf[:n])
        del self.buf[:n]
        return out

    def read_smtp_reply(self, timeout=12.0):
        lines = []
        while True:
            ln = self.readline(timeout=timeout)
            if not ln:
                raise EOFError("SMTP EOF")
            lines.append(ln.rstrip(b"\r\n"))
            if len(ln) >= 4 and ln[3:4] == b"-":
                continue
            code = int(ln[:3])
            return code, lines

    def read_imap_until(self, tag, timeout=15.0):
        untagged = []
        lit_bytes = []
        while True:
            ln = self.readline(timeout=timeout)
            if not ln:
                raise EOFError("IMAP EOF")
            m = re.search(rb"\{(\d+)\}\r\n$", ln)
            if m:
                n = int(m.group(1))
                body = self.read_exact(n, timeout=timeout)
                tail = self.readline(timeout=timeout)
                lit_bytes.append((ln, body, tail))
                untagged.append(ln)
                continue
            if ln.startswith(tag + b" "):
                return ln, untagged, lit_bytes
            untagged.append(ln)

    def close(self):
        if self.tls is not None:
            try:
                self.tls.unwrap()
                out = self.out_bio.read()
                if out:
                    self.tcp.send(out)
            except Exception:
                pass
        self.tcp.close()


def tls_ctx_v13(cert_pem):
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.load_verify_locations(cafile=cert_pem)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.maximum_version = ssl.TLSVersion.TLSv1_3
    ctx.check_hostname = True
    return ctx


def canonicalize_header_relaxed(name, raw_val):
    collapsed = re.sub(rb"[ \t\r\n]+", b" ", raw_val).strip(b" ")
    return name.lower() + b":" + collapsed + b"\r\n"


def verify_rfc8463_dkim(msg_bytes, dkim_pub_pem):
    """Parse RFC 5322 headers + body, verify bh= and Ed25519 signature using openssl pkeyutl."""
    sep = msg_bytes.find(b"\r\n\r\n")
    assert sep > 0, "missing CRLFCRLF in message"
    hdr_block = msg_bytes[:sep]
    body = msg_bytes[sep + 4:]
    headers = []
    for ln in hdr_block.split(b"\r\n"):
        if ln.startswith((b" ", b"\t")):
            assert headers, "orphan folded header"
            k, v = headers[-1]
            headers[-1] = (k, v + b"\r\n" + ln)
        else:
            k, v = ln.split(b":", 1)
            headers.append((k, v))
    dkim_val = None
    for k, v in headers:
        if k.lower() == b"dkim-signature":
            dkim_val = v
            break
    assert dkim_val is not None, "missing DKIM-Signature header"
    tags = {}
    for part in dkim_val.split(b";"):
        if b"=" in part:
            tk, tv = part.split(b"=", 1)
            tags[tk.strip().decode("ascii")] = tv.strip()
    assert tags["v"] == b"1", f"unexpected v={tags.get('v')!r}"
    assert tags["a"] == b"ed25519-sha256", f"unexpected a={tags.get('a')!r}"
    assert tags["c"] == b"relaxed/simple", f"unexpected c={tags.get('c')!r}"

    # RFC 6376 simple body hash
    bcanon = body
    while bcanon.endswith(b"\r\n\r\n"):
        bcanon = bcanon[:-2]
    if not bcanon:
        bcanon = b"\r\n"
    elif not bcanon.endswith(b"\r\n"):
        bcanon += b"\r\n"
    bh_got = base64.b64encode(hashlib.sha256(bcanon).digest())
    assert bh_got == re.sub(rb"\s+", b"", tags["bh"]), f"bh mismatch: {bh_got} != {tags['bh']}"

    sig_bytes = base64.b64decode(re.sub(rb"\s+", b"", tags["b"]))
    assert len(sig_bytes) == 64

    # Reconstruct signing input
    h_names = [x.strip().lower() for x in tags["h"].split(b":")]
    sign_in = bytearray()
    for target in h_names:
        for k, v in reversed(headers):
            if k.lower() == target:
                sign_in.extend(canonicalize_header_relaxed(k, v))
                break
    b_pos = dkim_val.rfind(b"b=")
    assert b_pos >= 0
    dkim_unsigned = dkim_val[:b_pos + 2]
    dkim_canon = canonicalize_header_relaxed(b"dkim-signature", dkim_unsigned)[:-2]
    sign_in.extend(dkim_canon)

    with tempfile.TemporaryDirectory() as td:
        in_p = os.path.join(td, "in.bin")
        sig_p = os.path.join(td, "sig.bin")
        open(in_p, "wb").write(bytes(sign_in))
        open(sig_p, "wb").write(sig_bytes)
        res = subprocess.run(
            ["openssl", "pkeyutl", "-verify", "-pubin", "-inkey", dkim_pub_pem, "-rawin", "-in", in_p, "-sigfile", sig_p],
            capture_output=True,
        )
        assert res.returncode == 0, f"openssl Ed25519 DKIM verify failed: {res.stderr.decode(errors='replace')}"


def expect_tls12_refused(wire, gmac, sport, dport, cert_pem):
    c = TcpConn(wire, gmac, sport, dport=dport)
    c.connect()
    ctx12 = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx12.load_verify_locations(cafile=cert_pem)
    ctx12.minimum_version = ssl.TLSVersion.TLSv1_2
    ctx12.maximum_version = ssl.TLSVersion.TLSv1_2
    mc = MailClient(c, ctx=ctx12)
    refused = False
    try:
        mc.upgrade_tls(timeout=6.0)
    except Exception:
        refused = True
    c.close()
    assert refused, f":{dport} unexpectedly accepted TLS 1.2!"
    say(f":{dport} TLS 1.2 downgrade refused")


def wait_wire_and_boot(portfile, gofile):
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", 0))
    srv.listen(1)
    port = srv.getsockname()[1]
    with open(portfile, "w") as f:
        f.write(f"{port}\n")
    srv.settimeout(90.0)
    conn, _ = srv.accept()
    srv.close()
    wire = Wire(conn)
    gmac_box = [None]
    deadline = time.time() + 45.0
    while time.time() < deadline and not os.path.exists(gofile):
        fr = wire.recv_frame()
        if fr is False:
            raise RuntimeError("wire closed before gofile")
        if fr is not None:
            maybe_answer_boot(wire, fr, gmac_box)
    if not os.path.exists(gofile):
        raise TimeoutError("gofile timeout")
    for _ in range(30):
        fr = wire.recv_frame()
        if fr is False or fr is None:
            break
        maybe_answer_boot(wire, fr, gmac_box)
    if gmac_box[0] is None:
        gmac_box[0] = bytes([0x52, 0x54, 0x00, 0x12, 0x34, 0x56])
    return wire, gmac_box[0]


def make_msg(from_addr, to_addr, subj, body_lines):
    msg = (
        f"From: {from_addr}\r\n"
        f"To: {to_addr}\r\n"
        f"Subject: {subj}\r\n"
        f"Date: Sat, 28 Nov 2026 21:30:00 +0000\r\n"
        f"Message-ID: <{subj.lower().replace(' ', '')}@local.test>\r\n"
        f"\r\n"
    ).encode("ascii")
    for ln in body_lines:
        msg += ln + b"\r\n"
    return msg


def dot_stuff_wire(msg):
    lines = msg.split(b"\r\n")
    out = []
    for ln in lines[:-1]:
        out.append(b"." + ln if ln.startswith(b".") else ln)
    return b"\r\n".join(out) + b"\r\n.\r\n"


def smtp_auth_plain_tok(user, pw):
    raw = b"\x00" + user.encode("ascii") + b"\x00" + pw.encode("ascii")
    return base64.b64encode(raw).decode("ascii")


def run_main(wire, gmac, cert_pem, dkim_pub_pem):
    ctx13 = tls_ctx_v13(cert_pem)
    sp = 42000

    # 1. TLS 1.2 downgrade refusals
    sp += 1
    expect_tls12_refused(wire, gmac, sp, 465, cert_pem)
    sp += 1
    expect_tls12_refused(wire, gmac, sp, 993, cert_pem)

    # 2. SMTPS :465 TLS 1.3 + AUTH PLAIN wrong & right + DKIM local delivery + Offline relay 451
    sp += 1
    c = TcpConn(wire, gmac, sp, 465)
    c.connect()
    mc = MailClient(c, ctx=ctx13)
    mc.upgrade_tls()
    assert mc.tls.version() == "TLSv1.3"
    code, _ = mc.read_smtp_reply()
    assert code == 220
    mc.send(b"EHLO mua.local.test\r\n")
    code, _ = mc.read_smtp_reply()
    assert code == 250
    bad_tok = smtp_auth_plain_tok("alice@local.test", "wrong-pass")
    mc.send(f"AUTH PLAIN {bad_tok}\r\n".encode())
    code, _ = mc.read_smtp_reply()
    assert code == 535, f"expected 535, got {code}"
    ok_tok = smtp_auth_plain_tok("alice@local.test", "alice-secret-pw")
    mc.send(f"AUTH PLAIN {ok_tok}\r\n".encode())
    code, _ = mc.read_smtp_reply()
    assert code == 235, f"expected 235, got {code}"
    mc.send(b"MAIL FROM:<alice@local.test>\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"RCPT TO:<bob@local.test>\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"DATA\r\n")
    assert mc.read_smtp_reply()[0] == 354
    msg1 = make_msg("alice@local.test", "bob@local.test", "MailOne", [b"Hello Bob", b".dot-line"])
    mc.send(dot_stuff_wire(msg1))
    code, _ = mc.read_smtp_reply()
    assert code == 250, f"expected 250 local delivery, got {code}"
    # Offline mode remote relay -> 451
    mc.send(b"MAIL FROM:<alice@local.test>\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"RCPT TO:<carol@remote.test>\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"DATA\r\n")
    assert mc.read_smtp_reply()[0] == 354
    mc.send(dot_stuff_wire(msg1))
    code, lines = mc.read_smtp_reply()
    assert code == 451, f"expected 451 offline relay, got {code} {lines}"
    mc.send(b"QUIT\r\n")
    assert mc.read_smtp_reply()[0] == 221
    mc.close()
    say("SMTPS :465 + Offline 451 PASS")

    # 3. :25 cleartext AUTH 530 + STARTTLS state reset (no pipelined MAIL) + second delivery
    sp += 1
    c = TcpConn(wire, gmac, sp, 25)
    c.connect()
    mc = MailClient(c, ctx=ctx13)
    assert mc.read_smtp_reply()[0] == 220
    mc.send(b"EHLO peer.test\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(f"AUTH PLAIN {ok_tok}\r\n".encode())
    code, _ = mc.read_smtp_reply()
    assert code == 530, f"expected 530 before STARTTLS, got {code}"
    mc.send(b"MAIL FROM:<alice@local.test>\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"STARTTLS\r\n")
    assert mc.read_smtp_reply()[0] == 220
    mc.upgrade_tls()
    assert mc.tls.version() == "TLSv1.3"
    # CVE-2021-33515: MAIL FROM right after STARTTLS without fresh EHLO MUST fail 503
    mc.send(b"MAIL FROM:<alice@local.test>\r\n")
    code, _ = mc.read_smtp_reply()
    assert code == 503, f"expected 503 state reset after STARTTLS, got {code}"
    mc.send(b"EHLO peer.test\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(f"AUTH PLAIN {ok_tok}\r\n".encode())
    assert mc.read_smtp_reply()[0] == 235
    mc.send(b"MAIL FROM:<alice@local.test>\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"RCPT TO:<bob@local.test>\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"DATA\r\n")
    assert mc.read_smtp_reply()[0] == 354
    msg2 = make_msg("alice@local.test", "bob@local.test", "MailTwo", [b"Second over STARTTLS"])
    mc.send(dot_stuff_wire(msg2))
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"QUIT\r\n")
    assert mc.read_smtp_reply()[0] == 221
    mc.close()
    say("SMTP :25 STARTTLS + state reset PASS")

    # 4. Negative: CVE-2021-33515 pipelined STARTTLS\r\nMAIL FROM:... rejected 501 + closed
    sp += 1
    c = TcpConn(wire, gmac, sp, 25)
    c.connect()
    mc = MailClient(c)
    assert mc.read_smtp_reply()[0] == 220
    mc.send(b"EHLO p.test\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"STARTTLS\r\nMAIL FROM:<evil@x.test>\r\n")
    code, lines = mc.read_smtp_reply()
    assert code == 501, f"expected 501 pipelining after STARTTLS, got {code} {lines}"
    c.close()
    say("CVE-2021-33515 pipelined STARTTLS refused 501")

    # 5. Negative: bare-LF \n.\r\n smuggling rejected 554
    sp += 1
    c = TcpConn(wire, gmac, sp, 25)
    c.connect()
    mc = MailClient(c)
    assert mc.read_smtp_reply()[0] == 220
    mc.send(b"EHLO p.test\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"MAIL FROM:<alice@local.test\r\nBcc:evil@x.test>\r\n")
    assert mc.read_smtp_reply()[0] == 501, "expected 501 on first CRLF-injected line"
    assert mc.read_smtp_reply()[0] == 501, "expected 501 on second CRLF-injected line"
    mc.send(b"MAIL FROM:<alice@local.test>\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"RCPT TO:<bob@local.test>\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"DATA\r\n")
    assert mc.read_smtp_reply()[0] == 354
    mc.send(b"Subject: smuggle\n.\r\nMAIL FROM:<evil@x.test>\r\n")
    code, lines = mc.read_smtp_reply()
    assert code in (500, 554), f"expected 500/554 bare LF smuggling rejection, got {code} {lines}"
    c.close()
    say("Bare-LF smuggling + CRLF header injection refused")

    # 6. Negative: > 1 MiB DATA returns 552
    sp += 1
    c = TcpConn(wire, gmac, sp, 465)
    c.connect()
    mc = MailClient(c, ctx=ctx13)
    mc.upgrade_tls()
    assert mc.read_smtp_reply()[0] == 220
    mc.send(b"EHLO big.test\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(f"AUTH PLAIN {ok_tok}\r\n".encode())
    assert mc.read_smtp_reply()[0] == 235
    mc.send(b"MAIL FROM:<alice@local.test>\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"RCPT TO:<bob@local.test>\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"DATA\r\n")
    assert mc.read_smtp_reply()[0] == 354
    hdr = b"From: alice@local.test\r\nTo: bob@local.test\r\nSubject: Big\r\n\r\n"
    mc.send(hdr)
    big_line = b"A" * 1000 + b"\r\n"
    got_552 = False
    for _ in range(1060):
        mc.send(big_line)
        if mc.tcp.peer_fin or mc.tcp.peer_rst or mc.buf:
            break
    code, _ = mc.read_smtp_reply()
    assert code == 552, f"expected 552 DATA > 1 MiB, got {code}"
    mc.close()
    say("DATA > 1 MiB refused 552")

    # 6b. Finding 1 controls: unauthenticated :25 unknown mailbox 550, open-relay 530,
    # unauthenticated :25 inbound delivered WITHOUT local DKIM-Signature, and authenticated
    # sender/From spoofing rejected 550 5.7.1.
    sp += 1
    c = TcpConn(wire, gmac, sp, 25)
    c.connect()
    mc = MailClient(c)
    assert mc.read_smtp_reply()[0] == 220
    mc.send(b"EHLO ext.remote.test\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"MAIL FROM:<spoof@local.test>\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"RCPT TO:<nobody@local.test>\r\n")
    code, lines = mc.read_smtp_reply()
    assert code == 550, f"expected 550 unknown local mailbox, got {code} {lines}"
    mc.send(b"RCPT TO:<carol@remote.test>\r\n")
    code, lines = mc.read_smtp_reply()
    assert code == 530, f"expected 530 unauthenticated relay refusal, got {code} {lines}"
    mc.send(b"RCPT TO:<bob@local.test>\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"DATA\r\n")
    assert mc.read_smtp_reply()[0] == 354
    spoof_in = make_msg("spoof@local.test", "bob@local.test", "InboundSpoof", [b"Unauthenticated inbound body"])
    mc.send(dot_stuff_wire(spoof_in))
    code, lines = mc.read_smtp_reply()
    assert code == 250, f"expected 250 unauthenticated inbound local delivery, got {code} {lines}"
    mc.send(b"QUIT\r\n")
    assert mc.read_smtp_reply()[0] == 221
    mc.close()

    sp += 1
    c = TcpConn(wire, gmac, sp, 465)
    c.connect()
    mc = MailClient(c, ctx=ctx13)
    mc.upgrade_tls()
    assert mc.read_smtp_reply()[0] == 220
    mc.send(b"EHLO mua.local.test\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(f"AUTH PLAIN {ok_tok}\r\n".encode())
    assert mc.read_smtp_reply()[0] == 235
    mc.send(b"MAIL FROM:<alice@local.test>\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"RCPT TO:<bob@local.test>\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"DATA\r\n")
    assert mc.read_smtp_reply()[0] == 354
    mc.send(dot_stuff_wire(make_msg("admin@local.test", "bob@local.test", "SpoofFrom", [b"Forged From"])))
    code, lines = mc.read_smtp_reply()
    assert code == 550, f"expected 550 5.7.1 spoofed From header, got {code} {lines}"
    mc.send(b"MAIL FROM:<bob@local.test>\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"RCPT TO:<bob@local.test>\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"DATA\r\n")
    assert mc.read_smtp_reply()[0] == 354
    mc.send(dot_stuff_wire(make_msg("bob@local.test", "bob@local.test", "SpoofMailFrom", [b"Forged MAIL FROM"])))
    code, lines = mc.read_smtp_reply()
    assert code == 550, f"expected 550 5.7.1 spoofed MAIL FROM, got {code} {lines}"
    mc.send(b"QUIT\r\n")
    assert mc.read_smtp_reply()[0] == 221
    mc.close()
    say("Unauthenticated :25 policy + anti-DKIM-oracle + sender-alignment 550 PASS")

    # 7. IMAPS :993 LOGIN, duplicate LOGIN BAD, traversal refusal, FETCH BODY.PEEK[], Ed25519 DKIM verify, STORE flags
    sp += 1
    c = TcpConn(wire, gmac, sp, 993)
    c.connect()
    mc = MailClient(c, ctx=ctx13)
    mc.upgrade_tls()
    assert mc.tls.version() == "TLSv1.3"
    greet = mc.readline()
    assert greet.startswith(b"* OK")
    mc.send(b"A1 LOGIN bob@local.test bob-secret-pw\r\n")
    tag_ln, _, _ = mc.read_imap_until(b"A1")
    assert b"OK" in tag_ln, f"IMAP login failed: {tag_ln}"
    mc.send(b"A1B LOGIN alice@local.test wrong-password\r\n")
    tag_ln, _, _ = mc.read_imap_until(b"A1B")
    assert b" BAD " in tag_ln, f"expected BAD on duplicate IMAPS LOGIN, got: {tag_ln}"
    mc.send(b"A2 SELECT ../../etc\r\n")
    tag_ln, _, _ = mc.read_imap_until(b"A2")
    assert b" NO " in tag_ln, f"expected NO traversal: {tag_ln}"
    mc.send(b"A3 SELECT INBOX\r\n")
    tag_ln, untagged, _ = mc.read_imap_until(b"A3")
    assert b"OK" in tag_ln and any(b"3 EXISTS" in u for u in untagged), f"SELECT INBOX bad: {tag_ln} {untagged}"
    mc.send(b"A4 FETCH 1:3 (FLAGS RFC822.SIZE BODY.PEEK[])\r\n")
    tag_ln, _, lits = mc.read_imap_until(b"A4")
    assert b"OK" in tag_ln and len(lits) == 3, f"FETCH bad: {tag_ln} lits={len(lits)}"
    signed_bodies = []
    unsigned_entries = []
    for ln, body, _ in lits:
        if b"Subject: InboundSpoof\r\n" in body:
            unsigned_entries.append((ln, body))
        else:
            signed_bodies.append(body)
    assert len(signed_bodies) == 2 and len(unsigned_entries) == 1, f"unexpected split signed={len(signed_bodies)} unsigned={len(unsigned_entries)}"
    un_ln, un_body = unsigned_entries[0]
    assert b"dkim-signature:" not in un_body.lower(), "unauthenticated :25 inbound mail must NOT carry a local DKIM-Signature"
    assert b"From: spoof@local.test\r\n" in un_body
    for body in signed_bodies:
        verify_rfc8463_dkim(body, dkim_pub_pem)
    assert any(b".dot-line\r\n" in body for body in signed_bodies), "dot-unstuffed .dot-line missing"
    un_seq = int(un_ln.split()[1])
    mc.send(f"A4B STORE {un_seq} +FLAGS (\\Deleted)\r\n".encode())
    assert b"OK" in mc.read_imap_until(b"A4B")[0]
    mc.send(b"A4C EXPUNGE\r\n")
    assert b"OK" in mc.read_imap_until(b"A4C")[0]
    mc.send(b"A4D SELECT INBOX\r\n")
    tag_ln, untagged, _ = mc.read_imap_until(b"A4D")
    assert b"OK" in tag_ln and any(b"2 EXISTS" in u for u in untagged), f"SELECT after expunge bad: {tag_ln} {untagged}"
    mc.send(b"A5 STORE 1 +FLAGS (\\Seen)\r\n")
    assert b"OK" in mc.read_imap_until(b"A5")[0]
    mc.send(b"A6 STORE 2 +FLAGS (\\Deleted)\r\n")
    assert b"OK" in mc.read_imap_until(b"A6")[0]
    mc.send(b"A7 LOGOUT\r\n")
    assert b"OK" in mc.read_imap_until(b"A7")[0]
    mc.close()
    say("IMAPS :993 + Ed25519 DKIM verify + Maildir flags PASS")


def run_persist(wire, gmac, cert_pem, dkim_pub_pem):
    ctx13 = tls_ctx_v13(cert_pem)
    c = TcpConn(wire, gmac, 42100, 993)
    c.connect()
    mc = MailClient(c, ctx=ctx13)
    mc.upgrade_tls()
    assert mc.readline().startswith(b"* OK")
    mc.send(b"P1 LOGIN bob@local.test bob-secret-pw\r\n")
    assert b"OK" in mc.read_imap_until(b"P1")[0]
    mc.send(b"P2 SELECT INBOX\r\n")
    tag_ln, untagged, _ = mc.read_imap_until(b"P2")
    assert b"OK" in tag_ln and any(b"2 EXISTS" in u for u in untagged)
    mc.send(b"P3 FETCH 1:2 (FLAGS BODY.PEEK[])\r\n")
    tag_ln, untagged, lits = mc.read_imap_until(b"P3")
    assert b"OK" in tag_ln and len(lits) == 2
    assert any(b"\\Seen" in ln for ln, _, _ in lits)
    assert any(b"\\Deleted" in ln for ln, _, _ in lits)
    for _, body, _ in lits:
        verify_rfc8463_dkim(body, dkim_pub_pem)
    mc.send(b"P4 EXPUNGE\r\n")
    tag_ln, untagged, _ = mc.read_imap_until(b"P4")
    assert b"OK" in tag_ln and any(b"EXPUNGE" in u for u in untagged)
    mc.send(b"P5 SELECT INBOX\r\n")
    tag_ln, untagged, _ = mc.read_imap_until(b"P5")
    assert b"OK" in tag_ln and any(b"1 EXISTS" in u for u in untagged)
    mc.send(b"P6 LOGOUT\r\n")
    mc.read_imap_until(b"P6")
    mc.close()
    say("Cold reboot Maildir persistence + EXPUNGE PASS")


def run_fill75(wire, gmac, cert_pem):
    ctx13 = tls_ctx_v13(cert_pem)
    c = TcpConn(wire, gmac, 42200, 465)
    c.connect()
    mc = MailClient(c, ctx=ctx13)
    mc.upgrade_tls()
    assert mc.read_smtp_reply()[0] == 220
    mc.send(b"EHLO fill.test\r\n")
    assert mc.read_smtp_reply()[0] == 250
    tok = smtp_auth_plain_tok("alice@local.test", "alice-secret-pw")
    mc.send(f"AUTH PLAIN {tok}\r\n".encode())
    assert mc.read_smtp_reply()[0] == 235
    mc.send(b"MAIL FROM:<alice@local.test>\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"RCPT TO:<bob@local.test>\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"DATA\r\n")
    assert mc.read_smtp_reply()[0] == 354
    hdr = b"From: alice@local.test\r\nTo: bob@local.test\r\nSubject: Fill75\r\n\r\n"
    mc.send(hdr)
    chunk = (b"X" * 1000 + b"\r\n") * 260
    mc.send(chunk + b".\r\n")
    code, lines = mc.read_smtp_reply()
    assert code == 452, f"expected 452 E_NOSPC at 25%% free floor, got {code} {lines}"
    mc.send(b"QUIT\r\n")
    mc.close()
    say("fill75 25% free-space floor refused 452 PASS")


def run_relay(wire, gmac, cert_pem, key_pem, dkim_pub_pem):
    ctx13 = tls_ctx_v13(cert_pem)
    srv_ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    srv_ctx.load_cert_chain(certfile=cert_pem, keyfile=key_pem)
    srv_ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    srv_ctx.maximum_version = ssl.TLSVersion.TLSv1_3
    mx_srv = MockMxServer(wire, gmac, srv_ctx)

    c = TcpConn(wire, gmac, 42300, 465, bg_handler=mx_srv)
    c.connect()
    mc = MailClient(c, ctx=ctx13)
    mc.upgrade_tls()
    assert mc.read_smtp_reply()[0] == 220
    mc.send(b"EHLO relay.test\r\n")
    assert mc.read_smtp_reply()[0] == 250
    tok = smtp_auth_plain_tok("alice@local.test", "alice-secret-pw")
    mc.send(f"AUTH PLAIN {tok}\r\n".encode())
    assert mc.read_smtp_reply()[0] == 235
    mc.send(b"MAIL FROM:<alice@local.test>\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"RCPT TO:<carol@remote.test>\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"DATA\r\n")
    assert mc.read_smtp_reply()[0] == 354
    msg = make_msg("alice@local.test", "carol@remote.test", "LiveRelay", [b"Relayed via DNS MX + STARTTLS"])
    mc.send(dot_stuff_wire(msg))
    code, lines = mc.read_smtp_reply(timeout=20.0)
    assert code == 250, f"expected 250 relay success, got {code} {lines}"
    assert len(mx_srv.relayed_msgs) == 1
    verify_rfc8463_dkim(mx_srv.relayed_msgs[0][1], dkim_pub_pem)
    mc.send(b"QUIT\r\n")
    mc.close()
    say("Live DNS MX + outbound STARTTLS TLS 1.3 relay + DKIM PASS")


def run_unsetclock(wire, gmac, cert_pem):
    ctx13 = tls_ctx_v13(cert_pem)
    for port in (465, 993):
        c = TcpConn(wire, gmac, 42400 + port, port)
        c.connect()
        mc = MailClient(c, ctx=ctx13)
        failed = False
        try:
            mc.upgrade_tls(timeout=6.0)
        except Exception:
            failed = True
        c.close()
        assert failed, f":{port} accepted TLS 1.3 with unset clock!"
    c = TcpConn(wire, gmac, 42425, 25)
    c.connect()
    mc = MailClient(c)
    assert mc.read_smtp_reply()[0] == 220
    mc.send(b"EHLO clk.test\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"STARTTLS\r\n")
    code, _ = mc.read_smtp_reply()
    assert code == 454, f"expected 454 STARTTLS with unset clock, got {code}"
    c.close()
    say("Unset CMOS clock fail-closed PASS")


def run_trial(wire, gmac, cert_pem):
    ctx13 = tls_ctx_v13(cert_pem)
    # 1. SMTPS write refused 451 E_ROFS
    c = TcpConn(wire, gmac, 42500, 465)
    c.connect()
    mc = MailClient(c, ctx=ctx13)
    mc.upgrade_tls()
    assert mc.read_smtp_reply()[0] == 220
    mc.send(b"EHLO trial.test\r\n")
    assert mc.read_smtp_reply()[0] == 250
    tok = smtp_auth_plain_tok("alice@local.test", "alice-secret-pw")
    mc.send(f"AUTH PLAIN {tok}\r\n".encode())
    assert mc.read_smtp_reply()[0] == 235
    mc.send(b"MAIL FROM:<alice@local.test>\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"RCPT TO:<bob@local.test>\r\n")
    assert mc.read_smtp_reply()[0] == 250
    mc.send(b"DATA\r\n")
    assert mc.read_smtp_reply()[0] == 354
    mc.send(dot_stuff_wire(make_msg("alice@local.test", "bob@local.test", "RoTest", [b"RO"])))
    code, _ = mc.read_smtp_reply()
    assert code == 451, f"expected 451 ROFS in trial mode, got {code}"
    mc.send(b"QUIT\r\n")
    mc.close()
    # 2. IMAPS read-only EXAMINE + FETCH PEEK succeeds
    c2 = TcpConn(wire, gmac, 42501, 993)
    c2.connect()
    mc2 = MailClient(c2, ctx=ctx13)
    mc2.upgrade_tls()
    assert mc2.readline().startswith(b"* OK")
    mc2.send(b"T1 LOGIN bob@local.test bob-secret-pw\r\n")
    assert b"OK" in mc2.read_imap_until(b"T1")[0]
    mc2.send(b"T2 EXAMINE INBOX\r\n")
    tag_ln, untagged, _ = mc2.read_imap_until(b"T2")
    assert b"OK" in tag_ln and any(b"1 EXISTS" in u for u in untagged)
    mc2.send(b"T3 FETCH 1 BODY.PEEK[]\r\n")
    tag_ln, _, lits = mc2.read_imap_until(b"T3")
    assert b"OK" in tag_ln and len(lits) == 1
    mc2.send(b"T4 LOGOUT\r\n")
    mc2.close()
    say("vfs1-trial read-only check PASS")


def selftest():
    # Self-test DNS encoding, dot-stuffing, and auth token formatting.
    assert dns_encode_name("mx.remote.test") == b"\x02mx\x06remote\x04test\x00"
    assert dot_stuff_wire(b"Subject: x\r\n\r\n.hi\r\n") == b"Subject: x\r\n\r\n..hi\r\n.\r\n"
    assert smtp_auth_plain_tok("a@b", "pw") == "AGFAYgBwdw=="
    print("AFRIMAIL PEER SELFTEST PASSED")
    return 0


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--selftest", action="store_true")
    ap.add_argument("--mode", choices=["main", "persist", "fill75", "relay", "unsetclock", "trial"])
    ap.add_argument("rest", nargs="*")
    args = ap.parse_args()
    if args.selftest:
        return selftest()
    portfile, gofile, donefile, failfile = args.rest[:4]
    extra = args.rest[4:]
    try:
        wire, gmac = wait_wire_and_boot(portfile, gofile)
        if args.mode == "main":
            run_main(wire, gmac, extra[0], extra[1])
        elif args.mode == "persist":
            run_persist(wire, gmac, extra[0], extra[1])
        elif args.mode == "fill75":
            run_fill75(wire, gmac, extra[0])
        elif args.mode == "relay":
            run_relay(wire, gmac, extra[0], extra[1], extra[2])
        elif args.mode == "unsetclock":
            run_unsetclock(wire, gmac, extra[0])
        elif args.mode == "trial":
            run_trial(wire, gmac, extra[0])
        with open(donefile, "w") as f:
            f.write("ok\n")
        return 0
    except Exception as exc:
        say(f"PEER ERROR: {exc!r}")
        traceback.print_exc()
        with open(failfile, "w") as f:
            f.write(traceback.format_exc())
        return 1


if __name__ == "__main__":
    sys.exit(main())
