#!/usr/bin/env python3
"""Deterministic Ethernet/DHCP/ARP/TCP/TLS1.3 peer for scripts/pc-compat-l2c-test.sh.

Modes:
  --selftest
  --mode main    <portfile> <gofile> <donefile> <failfile> <cert_pem>
  --mode persist <portfile> <gofile> <donefile> <failfile> <cert_pem>
  --mode trial   <portfile> <gofile> <donefile> <failfile> <cert_pem>
"""
import argparse
import importlib.util
import json
import os
import socket
import sys
import traceback

HERE = os.path.dirname(os.path.abspath(__file__))
_spec = importlib.util.spec_from_file_location("sc8b_peer", os.path.join(HERE, "afrihost-sc8b-peer.py"))
sc8b = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(sc8b)


def run_selftest():
    buf = bytearray(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nTEST")
    st, _, body = sc8b.parse_http_one(buf)
    assert st == 200 and body == b"TEST"
    sc8b.say("pc-compat-l2c-peer selftest OK")


def assert_hello(st, hdrs, body, want_counter, want_method="GET", want_body=""):
    assert st == 200, "hello expected 200 got %d body=%r" % (st, body)
    ct = hdrs.get("content-type", "")
    assert ct.startswith("application/json"), "bad content-type %r" % (ct,)
    obj = json.loads(body.decode("utf-8"))
    assert obj["counter"] == want_counter, "counter=%r expected %d (%r)" % (obj["counter"], want_counter, obj)
    assert obj["method"] == want_method, "method=%r expected %s" % (obj["method"], want_method)
    assert obj["https"] == "on", "https=%r" % (obj.get("https"),)
    assert obj["body"] == want_body, "body=%r expected %r" % (obj["body"], want_body)
    assert obj["mkdir_ok"] is True, obj
    assert obj["rename_ok"] is True, obj
    assert obj["fsync_ok"] is True, obj
    return obj


def run_main(wire, gmac, cert_pem):
    ctx = sc8b.tls_ctx_v13(cert_pem)
    sport = 51000

    # 1. Six keep-alive sequential requests over ONE TLS 1.3 connection (GET, POST, HEAD, 404, EACCES, GET).
    c_ka = sc8b.TcpConn(wire, gmac, sport, dport=443); sport += 1
    c_ka.connect()
    t = sc8b.TlsClient(c_ka, ctx)
    t.handshake(timeout=15.0)
    assert t.ssl.version() == "TLSv1.3", "expected TLSv1.3 got %r" % (t.ssl.version(),)

    t.send_all(b"GET /app/hello?name=world HTTP/1.1\r\nHost: afrisovera.local\r\n\r\n")
    st, hdrs, body = t.recv_http(timeout=20.0)
    obj1 = assert_hello(st, hdrs, body, 1, "GET", "")
    assert obj1["query"] == "name=world", obj1

    post_data = b"hello=world"
    post_req = (
        "POST /app/hello?op=add HTTP/1.1\r\nHost: afrisovera.local\r\n"
        "Content-Type: application/x-www-form-urlencoded\r\n"
        "Content-Length: %d\r\n\r\n" % len(post_data)
    ).encode() + post_data
    t.send_all(post_req)
    st, hdrs, body = t.recv_http(timeout=20.0)
    obj2 = assert_hello(st, hdrs, body, 2, "POST", "hello=world")
    assert obj2["query"] == "op=add", obj2

    t.send_all(b"HEAD /app/hello HTTP/1.1\r\nHost: afrisovera.local\r\n\r\n")
    st, hdrs, body = t.recv_http(is_head=True, timeout=20.0)
    assert st == 200 and body == b"", (st, body)

    t.send_all(b"GET /app/nope HTTP/1.1\r\nHost: afrisovera.local\r\n\r\n")
    st, _, _ = t.recv_http(timeout=15.0)
    assert st == 404, "unknown /app/nope expected 404 got %d" % st

    t.send_all(b"GET /app/escape HTTP/1.1\r\nHost: afrisovera.local\r\n\r\n")
    st, _, body = t.recv_http(timeout=20.0)
    assert st == 200, "escape cell expected 200 report got %d" % st
    txt = body.decode("utf-8", errors="replace")
    assert "eacces_key=-13" in txt, txt
    assert "eacces_sys=-13" in txt, txt
    assert "eacces_daraja=-13" in txt, txt
    assert "symlink=-1" in txt, txt

    t.send_all(b"GET /app/hello?seq=4 HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n")
    st, hdrs, body = t.recv_http(timeout=20.0)
    assert_hello(st, hdrs, body, 4, "GET", "")
    t.close()
    sc8b.say("PASS 1: keep-alive GET/POST/HEAD/404/escape-EACCES/GET over single TLS 1.3 stream")

    # 2. Eight more separate back-to-back TLS 1.3 requests -> 12 total hello calls (> N=8 slots).
    for expected in range(5, 13):
        st, hdrs, body = sc8b.tls_req(
            wire, gmac, sport, ctx,
            ("GET /app/hello?i=%d HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n" % expected).encode(),
            timeout=20.0,
        )
        sport += 1
        assert_hello(st, hdrs, body, expected, "GET", "")
    sc8b.say("PASS 2: 8 more back-to-back TLS 1.3 /app/hello calls (12 total, 0 slot leaks)")

    # 3. Traversal blocked upfront -> 403.
    st, _, _ = sc8b.tls_req(
        wire, gmac, sport, ctx,
        b"GET /app/%2e%2e/escape HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n",
    )
    sport += 1
    assert st == 403, "expected 403 for %2e%2e cell name, got %d" % st

    # 4. Bounded .nia WASM cell via SYS_AFRIGATE_CALL.
    st, hdrs, body = sc8b.tls_req(
        wire, gmac, sport, ctx,
        b"GET /app/niacell?msg=nia_ok HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n",
        timeout=20.0,
    )
    sport += 1
    assert st == 200 and body == b"NIA_GATE_OK\n", (st, hdrs, body)
    sc8b.say("PASS 3: bounded .nia WASM cell -> 200 NIA_GATE_OK")

    # 5. Infinite-loop CGI hits 5s watchdog -> 504 Gateway Timeout, then next /app/hello still works!
    st, _, _ = sc8b.tls_req(
        wire, gmac, sport, ctx,
        b"GET /app/loop HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n",
        timeout=25.0,
    )
    sport += 1
    assert st == 504, "infinite loop CGI expected 504 got %d" % st
    st, hdrs, body = sc8b.tls_req(
        wire, gmac, sport, ctx,
        b"GET /app/hello?after=timeout HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n",
        timeout=20.0,
    )
    sport += 1
    assert_hello(st, hdrs, body, 13, "GET", "")
    sc8b.say("PASS 4: 5s watchdog killed loop CGI -> 504, post-timeout /app/hello succeeded (counter=13)")


def run_persist(wire, gmac, cert_pem):
    ctx = sc8b.tls_ctx_v13(cert_pem)
    st, hdrs, body = sc8b.tls_req(
        wire, gmac, 51100, ctx,
        b"GET /app/hello?boot=2 HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n",
        timeout=20.0,
    )
    assert_hello(st, hdrs, body, 14, "GET", "")
    sc8b.say("PASS PERSIST: cold reboot kept /work/counter.txt -> counter=14")


def run_trial(wire, gmac, cert_pem):
    ctx = sc8b.tls_ctx_v13(cert_pem)
    st, _, body = sc8b.tls_req(
        wire, gmac, 51200, ctx,
        b"GET /app/hello?trial=1 HTTP/1.1\r\nHost: afrisovera.local\r\nConnection: close\r\n\r\n",
        timeout=20.0,
    )
    assert st == 403, "trial RO write expected 403 got %d body=%r" % (st, body)
    obj = json.loads(body.decode("utf-8"))
    assert obj["erofs"] is True and obj["counter"] == 14, obj
    sc8b.say("PASS TRIAL: vfs1-trial read-only returned -EROFS without mutating counter=14")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--selftest", action="store_true")
    ap.add_argument("--mode", choices=["main", "persist", "trial"])
    ap.add_argument("args", nargs="*")
    ns = ap.parse_args()
    if ns.selftest:
        run_selftest()
        return
    if not ns.mode or len(ns.args) != 5:
        ap.error("--mode and <portfile> <gofile> <donefile> <failfile> <cert_pem> required")
    portfile, gofile, donefile, failfile, cert_pem = ns.args

    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", 0))
    srv.listen(1)
    port = srv.getsockname()[1]
    with open(portfile, "w") as f:
        f.write(str(port))
    srv.settimeout(90.0)
    conn, _ = srv.accept()
    wire = sc8b.Wire(conn)
    try:
        gmac = sc8b.bootstrap_wire(wire, gofile)
        if ns.mode == "main":
            run_main(wire, gmac, cert_pem)
        elif ns.mode == "persist":
            run_persist(wire, gmac, cert_pem)
        else:
            run_trial(wire, gmac, cert_pem)
        with open(donefile, "w") as f:
            f.write("ok\n")
    except Exception:
        traceback.print_exc()
        with open(failfile, "w") as f:
            f.write("fail\n")
        sys.exit(1)
    finally:
        conn.close()
        srv.close()


if __name__ == "__main__":
    main()
