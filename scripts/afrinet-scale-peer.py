#!/usr/bin/env python3
"""Deterministic two-wire Ethernet/ARP/IPv4/TCP/UDP peer for scripts/pc-afrinet-scale-test.sh.

Supports:
  --selftest
      Offline frame/NAT/TCP/DNS builder and checksum check.
  <portfile> <go_nat> <done_nat> <go_host> <done_file> <fail_file>
      Bind two TCP wire sockets (WAN eth0, LAN eth1), write '<wan_port> <lan_port>' to <portfile>,
      and verify:
        Phase 1 (<go_nat>): Multi-NIC L3 NAT/SNAT forwarding across eth1 (LAN 192.168.50.10) <->
          eth0 (WAN 203.0.113.10 -> 198.51.100.2:8080) with TTL decrement (64->63) & checksums.
        Phase 2 (<go_host>): Simultaneous 4-socket S3 outbound TCP connections (198.51.100.2:8080)
          interleaved with inbound HTTP :80 and DNS udp:53 requests against 203.0.113.10.
"""
import os
import select
import socket
import struct
import sys
import time

WAN_GUEST_MAC = bytes.fromhex("525400120001")
LAN_GUEST_MAC = bytes.fromhex("525400120002")
ROUTER_MAC = bytes.fromhex("5255cb007101")
LAN_HOST_MAC = bytes.fromhex("025000000010")

WAN_GUEST_IP = bytes([203, 0, 113, 10])
WAN_GW_IP = bytes([203, 0, 113, 1])
WAN_PEER_IP = bytes([198, 51, 100, 2])
WAN_INBOUND_SRC = bytes([198, 51, 100, 5])
LAN_GW_IP = bytes([192, 168, 50, 1])
LAN_HOST_IP = bytes([192, 168, 50, 10])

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


def build_arp(op, sha, spa, tha, tpa, dst_mac):
    return (
        dst_mac + sha + b"\x08\x06"
        + struct.pack(">HHBBH", 1, 0x0800, 6, 4, op)
        + sha + spa + tha + tpa
    )


def build_udp_frame(dst_mac, src_mac, src_ip, dst_ip, sport, dport, payload):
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
    return dst_mac + src_mac + b"\x08\x00" + ip + udp


def build_tcp_frame(dst_mac, src_mac, src_ip, dst_ip, sport, dport, seq, ack, flags, payload=b""):
    tcp = struct.pack(">HHIIBBHHH", sport, dport, seq & 0xFFFFFFFF, ack & 0xFFFFFFFF, 0x50, flags, 0xFFFF, 0, 0) + payload
    pseudo = src_ip + dst_ip + bytes([0, 6]) + struct.pack(">H", len(tcp))
    ck = csum(pseudo + tcp)
    tcp = tcp[:16] + struct.pack(">H", ck) + tcp[18:]
    total = 20 + len(tcp)
    ip = struct.pack(">BBHHHBBH", 0x45, 0, total, 0x3344, 0, 64, 6, 0) + src_ip + dst_ip
    ip = ip[:10] + struct.pack(">H", csum(ip)) + ip[12:]
    return dst_mac + src_mac + b"\x08\x00" + ip + tcp


def parse_arp(fr):
    if len(fr) < 42 or fr[12:14] != b"\x08\x06":
        return None
    op = (fr[20] << 8) | fr[21]
    return op, fr[22:28], fr[28:32], fr[32:38], fr[38:42]


def parse_udp(fr):
    if len(fr) < 42 or fr[12:14] != b"\x08\x00" or fr[23] != 17:
        return None
    ihl = (fr[14] & 0x0F) * 4
    total = (fr[16] << 8) | fr[17]
    u = 14 + ihl
    if ihl < 20 or total < ihl + 8 or len(fr) < 14 + total:
        return None
    sport, dport, ulen, _ = struct.unpack(">HHHH", fr[u:u + 8])
    if ulen < 8 or u + ulen > 14 + total:
        return None
    return fr[26:30], fr[30:34], fr[22], sport, dport, fr[u + 8:u + ulen]


def parse_tcp(fr):
    if len(fr) < 54 or fr[12:14] != b"\x08\x00" or fr[23] != 6:
        return None
    ihl = (fr[14] & 0x0F) * 4
    total = (fr[16] << 8) | fr[17]
    t = 14 + ihl
    if ihl < 20 or total < ihl + 20 or len(fr) < 14 + total:
        return None
    sport, dport, seq, ack, off_b, flags = struct.unpack(">HHIIBB", fr[t:t + 14])
    hlen = (off_b >> 4) * 4
    if hlen < 20 or ihl + hlen > total:
        return None
    ip_hdr = fr[14:14 + ihl]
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
        "payload": fr[t + hlen:14 + total],
        "ip_ok": verify_ipv4_cksum(ip_hdr),
        "tcp_ok": verify_tcp_cksum(fr[26:30], fr[30:34], tcp_seg),
    }


def make_dns_query(qid, qname, qtype=1):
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
    qid, flags, qd, an, _ns, _ar = struct.unpack(">HHHHHH", pkt[:12])
    qr = (flags >> 15) & 1
    aa = (flags >> 10) & 1
    ra = (flags >> 7) & 1
    rcode = flags & 0x0F
    return {"id": qid, "qr": qr, "aa": aa, "ra": ra, "rcode": rcode, "qd": qd, "an": an}


def run_selftest():
    fr = build_tcp_frame(
        WAN_GUEST_MAC, ROUTER_MAC, WAN_PEER_IP, WAN_GUEST_IP, 8080, 51234, 100, 1, 0x18, b"OK"
    )
    p = parse_tcp(fr)
    assert p is not None and p["ip_ok"] and p["tcp_ok"] and p["payload"] == b"OK"
    q = make_dns_query(0x4242, "www.afrisovera.local")
    d = parse_dns_reply(q)
    assert d is not None and d["id"] == 0x4242 and d["qr"] == 0
    say("afrinet-scale-peer selftest OK")


class WanServer:
    """Answers connections from WAN_GUEST_IP to WAN_PEER_IP:8080 (NATed LAN and S3Multi)."""

    def __init__(self, wire):
        self.wire = wire
        self.conns = {}
        self.completed = 0
        self.hold_reply = False
        self.held = []

    def feed(self, t):
        if t["src_ip"] != WAN_GUEST_IP or t["dst_ip"] != WAN_PEER_IP or t["dport"] != 8080:
            return False
        assert t["ip_ok"] and t["tcp_ok"], "WAN TCP checksum failed"
        key = t["sport"]
        flags = t["flags"]
        if flags & 0x04:
            self.conns.pop(key, None)
            return True
        if (flags & 0x12) == 0x02:
            seq0 = 0x5000_0000 + key
            st = {"srv_seq": seq0 + 1, "cli_ack": t["seq"] + 1, "replied": False}
            self.conns[key] = st
            self.wire.send_frame(
                build_tcp_frame(
                    WAN_GUEST_MAC, ROUTER_MAC, WAN_PEER_IP, WAN_GUEST_IP,
                    8080, key, seq0, st["cli_ack"], 0x12,
                )
            )
            return True
        st = self.conns.get(key)
        if st is None:
            return True
        if len(t["payload"]) > 0:
            st["cli_ack"] = (t["seq"] + len(t["payload"])) & 0xFFFFFFFF
            self.wire.send_frame(
                build_tcp_frame(
                    WAN_GUEST_MAC, ROUTER_MAC, WAN_PEER_IP, WAN_GUEST_IP,
                    8080, key, st["srv_seq"], st["cli_ack"], 0x10,
                )
            )
            if not st["replied"]:
                st["replied"] = True
                if self.hold_reply:
                    self.held.append(key)
                else:
                    self._send_reply(key)
        elif flags & 0x01:
            st["cli_ack"] = (t["seq"] + 1) & 0xFFFFFFFF
            self.wire.send_frame(
                build_tcp_frame(
                    WAN_GUEST_MAC, ROUTER_MAC, WAN_PEER_IP, WAN_GUEST_IP,
                    8080, key, st["srv_seq"], st["cli_ack"], 0x11,
                )
            )
            self.conns.pop(key, None)
        return True

    def release_held(self):
        self.hold_reply = False
        while self.held:
            k = self.held.pop(0)
            if k in self.conns:
                self._send_reply(k)

    def _send_reply(self, key):
        st = self.conns.get(key)
        if st is None:
            return
        body = b"OK"
        resp = b"HTTP/1.0 200 OK\r\nContent-Length: 2\r\n\r\n" + body
        self.wire.send_frame(
            build_tcp_frame(
                WAN_GUEST_MAC, ROUTER_MAC, WAN_PEER_IP, WAN_GUEST_IP,
                8080, key, st["srv_seq"], st["cli_ack"], 0x19, resp,
            )
        )
        st["srv_seq"] = (st["srv_seq"] + len(resp) + 1) & 0xFFFFFFFF
        self.completed += 1


def handle_common_arp(wire, fr, guest_mac, our_ip, our_mac):
    a = parse_arp(fr)
    if a is None:
        return False
    op, sha, _spa, _tha, tpa = a
    if op == 1 and tpa == our_ip:
        wire.send_frame(build_arp(2, our_mac, our_ip, sha, a[2], sha))
        return True
    return False


def main():
    if len(sys.argv) == 2 and sys.argv[1] == "--selftest":
        run_selftest()
        return 0
    if len(sys.argv) != 7:
        print(
            "usage: afrinet-scale-peer.py <portfile> <go_nat> <done_nat> <go_host> <done_file> <fail_file>",
            file=sys.stderr,
        )
        return 2

    portfile, go_nat, done_nat, go_host, done_file, fail_file = sys.argv[1:7]
    wan_srv = socket.create_server(("127.0.0.1", 0))
    lan_srv = socket.create_server(("127.0.0.1", 0))
    wan_srv.settimeout(60.0)
    lan_srv.settimeout(60.0)
    with open(portfile, "w") as f:
        f.write(f"{wan_srv.getsockname()[1]} {lan_srv.getsockname()[1]}")
    say(f"listening wan={wan_srv.getsockname()[1]} lan={lan_srv.getsockname()[1]}")

    wan_sock, _ = wan_srv.accept()
    lan_sock, _ = lan_srv.accept()
    wan_srv.close()
    lan_srv.close()

    wan = Wire(wan_sock, "wan")
    lan = Wire(lan_sock, "lan")
    wan_srv_ep = WanServer(wan)

    nat_arp_sent = False
    nat_arp_ok = False
    nat_syn_sent = False
    nat_synack_ok = False
    nat_req_sent = False
    nat_http_ok = False
    nat_done_written = False

    host_started = False
    host_inbound_sent = False
    http_cli = {"sport": 54322, "seq": 0x7000_0001, "ack": 0, "state": "idle", "rx": bytearray()}
    dns_qid = 0x5152
    dns_sport = 54321
    dns_ok = False
    http_ok = False

    try:
        deadline = time.time() + 180.0
        while time.time() < deadline:
            rlist, _, _ = select.select([wan.s, lan.s], [], [], 0.02)
            for s in rlist:
                if s is wan.s:
                    for fr in wan.drain_frames():
                        if handle_common_arp(wan, fr, WAN_GUEST_MAC, WAN_GW_IP, ROUTER_MAC):
                            continue
                        u = parse_udp(fr)
                        if u is not None and host_inbound_sent and u[0] == WAN_GUEST_IP and u[3] == 53 and u[4] == dns_sport:
                            rep = parse_dns_reply(u[5])
                            if rep and rep["id"] == dns_qid and rep["qr"] == 1 and rep["aa"] == 1 and rep["ra"] == 0 and rep["rcode"] == 0 and rep["an"] >= 1:
                                dns_ok = True
                                say("inbound DNS :53 reply verified (AA=1 RCODE=0)")
                            continue
                        t = parse_tcp(fr)
                        if t is None:
                            continue
                        if wan_srv_ep.feed(t):
                            continue
                        if host_inbound_sent and t["src_ip"] == WAN_GUEST_IP and t["dst_ip"] == WAN_INBOUND_SRC and t["sport"] == 80 and t["dport"] == http_cli["sport"]:
                            assert t["ip_ok"] and t["tcp_ok"], "inbound HTTP reply bad checksum"
                            if http_cli["state"] == "syn_sent" and (t["flags"] & 0x12) == 0x12:
                                http_cli["ack"] = (t["seq"] + 1) & 0xFFFFFFFF
                                http_cli["state"] = "estab"
                                req = b"GET / HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n"
                                wan.send_frame(
                                    build_tcp_frame(
                                        WAN_GUEST_MAC, ROUTER_MAC, WAN_INBOUND_SRC, WAN_GUEST_IP,
                                        http_cli["sport"], 80, http_cli["seq"], http_cli["ack"], 0x18, req,
                                    )
                                )
                                http_cli["seq"] = (http_cli["seq"] + len(req)) & 0xFFFFFFFF
                            elif http_cli["state"] == "estab":
                                if len(t["payload"]) > 0:
                                    http_cli["rx"].extend(t["payload"])
                                    http_cli["ack"] = (t["seq"] + len(t["payload"])) & 0xFFFFFFFF
                                    wan.send_frame(
                                        build_tcp_frame(
                                            WAN_GUEST_MAC, ROUTER_MAC, WAN_INBOUND_SRC, WAN_GUEST_IP,
                                            http_cli["sport"], 80, http_cli["seq"], http_cli["ack"], 0x10,
                                        )
                                    )
                                if t["flags"] & 0x01:
                                    http_cli["ack"] = (t["seq"] + len(t["payload"]) + 1) & 0xFFFFFFFF
                                    wan.send_frame(
                                        build_tcp_frame(
                                            WAN_GUEST_MAC, ROUTER_MAC, WAN_INBOUND_SRC, WAN_GUEST_IP,
                                            http_cli["sport"], 80, http_cli["seq"], http_cli["ack"], 0x11,
                                        )
                                    )
                                    http_cli["state"] = "done"
                                if b"200 OK" in http_cli["rx"] and b"<h1>AfriHost OK</h1>" in http_cli["rx"]:
                                    http_ok = True
                                    say("inbound HTTP :80 reply verified (200 OK)")
                elif s is lan.s:
                    for fr in lan.drain_frames():
                        a = parse_arp(fr)
                        if a is not None:
                            op, sha, spa, _tha, tpa = a
                            if op == 2 and spa == LAN_GW_IP and not nat_arp_ok:
                                assert sha == LAN_GUEST_MAC, f"bad eth1 MAC {sha.hex()}"
                                nat_arp_ok = True
                                say(f"LAN ARP resolved 192.168.50.1 -> {sha.hex(':')}")
                            elif op == 1 and tpa == LAN_HOST_IP:
                                lan.send_frame(build_arp(2, LAN_HOST_MAC, LAN_HOST_IP, sha, spa, sha))
                            continue
                        t = parse_tcp(fr)
                        if t is not None and t["src_ip"] == WAN_PEER_IP and t["dst_ip"] == LAN_HOST_IP and t["dport"] == 51234:
                            assert t["ip_ok"] and t["tcp_ok"], "un-NAT LAN frame checksum failed"
                            assert t["ttl"] == 63, f"expected decremented TTL 63, got {t['ttl']}"
                            if (t["flags"] & 0x12) == 0x12 and not nat_synack_ok:
                                nat_synack_ok = True
                                say("LAN received un-NAT SYN+ACK (TTL=63)")
                                if not nat_req_sent:
                                    nat_req_sent = True
                                    req = b"GET /nat HTTP/1.0\r\n\r\n"
                                    lan.send_frame(
                                        build_tcp_frame(
                                            LAN_GUEST_MAC, LAN_HOST_MAC, LAN_HOST_IP, WAN_PEER_IP,
                                            51234, 8080, 0x3000_0001, (t["seq"] + 1) & 0xFFFFFFFF, 0x18, req,
                                        )
                                    )
                            elif len(t["payload"]) > 0 and b"200 OK" in t["payload"] and b"OK" in t["payload"]:
                                nat_http_ok = True
                                say("LAN received un-NAT HTTP 200 OK across eth1<->eth0")
                                lan.send_frame(
                                    build_tcp_frame(
                                        LAN_GUEST_MAC, LAN_HOST_MAC, LAN_HOST_IP, WAN_PEER_IP,
                                        51234, 8080, 0x3000_0018, (t["seq"] + len(t["payload"]) + 1) & 0xFFFFFFFF, 0x11,
                                    )
                                )

            # Phase 1 state transitions
            if os.path.exists(go_nat) and not nat_done_written:
                if not nat_arp_sent:
                    nat_arp_sent = True
                    lan.send_frame(
                        build_arp(1, LAN_HOST_MAC, LAN_HOST_IP, b"\x00" * 6, LAN_GW_IP, b"\xff" * 6)
                    )
                elif nat_arp_ok and not nat_syn_sent:
                    nat_syn_sent = True
                    lan.send_frame(
                        build_tcp_frame(
                            LAN_GUEST_MAC, LAN_HOST_MAC, LAN_HOST_IP, WAN_PEER_IP,
                            51234, 8080, 0x3000_0000, 0, 0x02,
                        )
                    )
                if nat_http_ok:
                    nat_done_written = True
                    wan_srv_ep.hold_reply = True
                    wan_srv_ep.completed = 0
                    with open(done_nat, "w") as f:
                        f.write("nat ok\n")
                    say("Phase 1 NAT complete (holding WanServer replies for Phase 2)")

            # Phase 2 state transitions
            if os.path.exists(go_host):
                if not host_started:
                    host_started = True
                if not host_inbound_sent:
                    host_inbound_sent = True
                    http_cli["state"] = "syn_sent"
                    wan.send_frame(
                        build_tcp_frame(
                            WAN_GUEST_MAC, ROUTER_MAC, WAN_INBOUND_SRC, WAN_GUEST_IP,
                            http_cli["sport"], 80, http_cli["seq"] - 1, 0, 0x02,
                        )
                    )
                    q = make_dns_query(dns_qid, "www.afrisovera.local", 1)
                    wan.send_frame(
                        build_udp_frame(
                            WAN_GUEST_MAC, ROUTER_MAC, WAN_INBOUND_SRC, WAN_GUEST_IP,
                            dns_sport, 53, q,
                        )
                    )
                    wan_srv_ep.release_held()
                    say("interleaved inbound :80 + :53 alongside active S3Multi")
                elif len(wan_srv_ep.held) > 0:
                    wan_srv_ep.release_held()

                if dns_ok and http_ok and wan_srv_ep.completed >= 4:
                    with open(done_file, "w") as f:
                        f.write("all ok\n")
                    say("Phase 2 concurrent S3+AfriHost complete")
                    return 0

        raise TimeoutError(
            f"timeout nat_http={nat_http_ok} s3_done={wan_srv_ep.completed} http={http_ok} dns={dns_ok}"
        )
    except Exception as exc:
        say(f"FAIL: {exc}")
        with open(fail_file, "w") as f:
            f.write(str(exc) + "\n")
        return 1


if __name__ == "__main__":
    sys.exit(main())
