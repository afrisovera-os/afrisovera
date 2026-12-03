#!/usr/bin/env bash
# pc-dira25: Wave 18-B verification for modern pure-Rust Dira 2.5 engine on the PC kernel.
# Verifies gzip and deflate Content-Encoding, partitioned RFC 6265 CookieJar with cross-domain rejection,
# CSS Grid/var/calc/@media/:hover, inline vector SVG, GIF89a LZW image decoding, multi-tab strip,
# interactive POST form submission, clean cell frame reclamation, and zero display row drift.
#
#   scripts/pc-dira25-test.sh              # grader selftest + live QEMU PC test suite
#   scripts/pc-dira25-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"

clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//'; }

grade() { # grade <serial_log> <server_log>
    local fail=0 S SRV
    _f() { echo "  FAIL: $1"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL: missing serial log"; return 1; }
    [ -r "$2" ] || { echo "  FAIL: missing server log"; return 1; }
    S="$(clean "$1")"
    SRV="$(cat "$2")"

    grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$S" && _f "the kernel panicked"
    grep -aqE '^\[dira25\] cookie rejected on 10\.0\.2\.2$' <<< "$S" || _f "cross-domain evil.org cookie was not rejected"
    grep -aqE '^\[dira25\] load enc=gzip cookies=1 bytes=[1-9][0-9]*$' <<< "$S" || _f "gzip web2 page load did not succeed"
    grep -aqE '^\[dira25\] load enc=deflate cookies=1 bytes=[1-9][0-9]*$' <<< "$S" || _f "deflate redirect+cookie load did not succeed"
    grep -aqF "W18_DEFLATE_COOKIE_OK" <<< "$S" || _f "deflate+cookie page text did not render"

    grep -aqE '^\[dira25\] assets boxes=[1-9][0-9]* imgs=2/2 forms=1 inputs=2$' <<< "$S" || _f "graphical SVG + GIF89a + form assets did not all load (expected imgs=2/2 forms=1 inputs=2)"
    grep -aqE '^\[dira25\] tab new=1 total=2$' <<< "$S" || _f "Ctrl+T did not open tab 2"
    grep -aqE '^\[dira25\] tab select=0 total=2$' <<< "$S" || _f "tab switch back to tab 0 failed"
    grep -aqE '^\[dira25\] tab select=1 total=2$' <<< "$S" || _f "tab switch to tab 1 failed"
    grep -aqE '^\[dira25\] tab close=1 total=1$' <<< "$S" || _f "Ctrl+W did not close tab 1"
    grep -aqE '^\[dira25\] submit form=0 method=post$' <<< "$S" || _f "keyboard form submission did not trigger POST"
    grep -aqE '^\[dira\] closed \(q\)$' <<< "$S" || _f "Dira window did not close cleanly on q"

    [ "$(grep -acE '^\[dira\] frames in use ([0-9]+) before and \1 after \(ok\)$' <<< "$S")" -ge 3 ] \
        || _f "Dira frame pool did not return all frames after all 3 runs"
    grep -aqF "frames in use" <<< "$S" && grep -aqF "(WRONG)" <<< "$S" && _f "Dira frame leak reported by kernel"
    grep -aqE '^\[desk\] verify: 0 of [0-9]+ rows differ' <<< "$S" || _f "desk verify reported differing rows"
    grep -aqE '^\[desk\] verify: [1-9][0-9]* of ' <<< "$S" && _f "desk verify reported stale rows"
    grep -aq "heap:" <<< "$S" || _f "the shell stopped answering"

    [ "$(grep -acF "SERVER_GIF_COOKIE_CLEAN=1" <<< "$SRV")" -ge 3 ] || _f "subresource GIF fetch missed valid cookie after tab switches/close"
    grep -aqF "SERVER_CHECK_COOKIE_OK=1" <<< "$SRV" || _f "redirect /check did not carry hop cookie"
    grep -aqF "SERVER_POST_OK=1" <<< "$SRV" || _f "POST /submit did not receive form body msg=jambo!"
    grep -aqF "SERVER_POST_COOKIE_CLEAN=1" <<< "$SRV" || _f "POST /submit did not send valid cookie or leaked bad cookie"

    return "$fail"
}

GOOD_SER='[dira] built-in Dira: 954364 bytes
[dira25] cookie rejected on 10.0.2.2
[dira25] load enc=gzip cookies=1 bytes=920
[dira] frames in use 1200 before and 1200 after (ok)
[dira25] load enc=deflate cookies=1 bytes=140
| W18_DEFLATE_COOKIE_OK
[dira] frames in use 1200 before and 1200 after (ok)
[gui] Tonga desktop rendered; type clear to return to console
[desk] cell: opened by Dira (built-in) (signed)
[dira] window 80x28
[dira25] load enc=gzip cookies=1 bytes=920
[dira25] assets boxes=12 imgs=2/2 forms=1 inputs=2
[dira25] tab new=1 total=2
[dira25] tab select=0 total=2
[dira25] tab select=1 total=2
[dira25] tab close=1 total=1
[dira25] submit form=0 method=post
[dira25] load enc=gzip cookies=1 bytes=180
[dira] http://10.0.2.2:18745/submit: 200 OK, 180 bytes in 12 ms, at 10.0.2.2; 32 letters, 2 rows, 0 links
[dira] closed (q)
[desk] cell window closed: the app ended (0 event(s) dropped, grid hash 1234567890abcdef)
[dira] frames in use 1360 before and 1360 after (ok)
[desk] verify: 0 of 768 rows differ after a full redraw (2 partial frame(s) drawn before it)
heap: 400000 used'

GOOD_SRV='SERVER_GIF_COOKIE_CLEAN=1
SERVER_GIF_COOKIE_CLEAN=1
SERVER_GIF_COOKIE_CLEAN=1
SERVER_CHECK_COOKIE_OK=1
SERVER_POST_OK=1
SERVER_POST_COOKIE_CLEAN=1'

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/pc-dira25-selftest.XXXXXX")" || return 1
    arm() {
        local name="$1" exp="$2" got=red
        printf '%s\n' "$3" > "$D/s.log"
        printf '%s\n' "$4" > "$D/srv.log"
        if grade "$D/s.log" "$D/srv.log" > "$D/out.log" 2>&1; then got=green; fi
        if [ "$got" = "$exp" ]; then
            pass=$((pass + 1)); echo "    arm $name: $got (expected $exp) OK"
        else
            bad=$((bad + 1)); echo "    arm $name: $got (expected $exp) GRADER BUG"; cat "$D/out.log"
        fi
    }
    echo "  --- grader selftest (no QEMU) ---"
    arm green green "$GOOD_SER" "$GOOD_SRV"
    arm panic red "$GOOD_SER"$'\n''KERNEL PANIC: test' "$GOOD_SRV"
    arm missing-gzip red "$(sed 's/enc=gzip/enc=identity/' <<< "$GOOD_SER")" "$GOOD_SRV"
    arm missing-deflate red "$(grep -v 'W18_DEFLATE_COOKIE_OK' <<< "$GOOD_SER")" "$GOOD_SRV"
    arm missing-cookie-reject red "$(grep -v 'cookie rejected' <<< "$GOOD_SER")" "$GOOD_SRV"
    arm bad-assets red "$(sed 's/imgs=2\/2/imgs=1\/2/' <<< "$GOOD_SER")" "$GOOD_SRV"
    arm missing-tabs red "$(grep -v 'tab close=1' <<< "$GOOD_SER")" "$GOOD_SRV"
    arm missing-post red "$(grep -v 'submit form=0' <<< "$GOOD_SER")" "$GOOD_SRV"
    arm frame-leak red "$(sed 's/1360 before and 1360 after (ok)/1360 before and 1372 after (WRONG)/' <<< "$GOOD_SER")" "$GOOD_SRV"
    arm stale-rows red "$(sed 's/verify: 0 of 768/verify: 4 of 768/' <<< "$GOOD_SER")" "$GOOD_SRV"
    arm server-post-fail red "$GOOD_SER" "$(grep -v 'SERVER_POST_OK=1' <<< "$GOOD_SRV")"
    arm server-cookie-leak red "$GOOD_SER" "$(grep -v 'SERVER_POST_COOKIE_CLEAN=1' <<< "$GOOD_SRV")"
    arm tab-cookie-wiped red "$GOOD_SER" "$(awk '!/SERVER_GIF_COOKIE_CLEAN=1/ || ++c <= 1' <<< "$GOOD_SRV")"
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ]
}

echo "== pc-dira25: Wave 18-B Dira 2.5 browser engine on PC kernel =="
selftest || { echo "PC DIRA25 TEST FAILED (grader selftest)"; exit 1; }
if [ "${1:-}" = "--selftest" ]; then
    echo "PC DIRA25 SELFTEST ONLY; no QEMU run spent"
    exit 0
fi

BL="$(mktemp)"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
if [ ! -r "$PC_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    rm -f "$BL"
    echo "PC DIRA25 TEST FAILED (harness: $PC_EFI was not built)"
    exit 1
fi
rm -f "$BL"

export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"
W="$(mktemp -d "$T/pc-dira25.XXXXXX")"
PORT="${DIRA25_PORT:-18745}"
SER_PORT="${DIRA25_SER:-5974}"
QMP_PORT="${DIRA25_QMP:-5975}"

$PY -u - "$PORT" "$W/server.log" > "$W/http_srv.err" 2>&1 << 'PYSRV' &
import gzip, http.server, socketserver, sys, zlib

PORT = int(sys.argv[1])
LOG = open(sys.argv[2], "w", encoding="utf-8", buffering=1)

def make_gif_16x16():
    pixels = [((x // 4 + y // 4) & 3) for y in range(16) for x in range(16)]
    min_cs = 2
    clear_code = 1 << min_cs
    eoi_code = clear_code + 1
    next_code = eoi_code + 1
    code_size = min_cs + 1
    table = {(i,): i for i in range(clear_code)}
    codes = [(clear_code, code_size)]
    cur = ()
    for p in pixels:
        nxt = cur + (p,)
        if nxt in table:
            cur = nxt
        else:
            codes.append((table[cur], code_size))
            if next_code < 4096:
                table[nxt] = next_code
                next_code += 1
                if next_code - 1 == (1 << code_size) and code_size < 12:
                    code_size += 1
            else:
                codes.append((clear_code, code_size))
                table = {(i,): i for i in range(clear_code)}
                next_code = eoi_code + 1
                code_size = min_cs + 1
            cur = (p,)
    if cur:
        codes.append((table[cur], code_size))
    codes.append((eoi_code, code_size))
    bitbuf, bitcnt, lzw = 0, 0, bytearray()
    for c, sz in codes:
        bitbuf |= (c & ((1 << sz) - 1)) << bitcnt
        bitcnt += sz
        while bitcnt >= 8:
            lzw.append(bitbuf & 0xFF)
            bitbuf >>= 8
            bitcnt -= 8
    if bitcnt > 0:
        lzw.append(bitbuf & 0xFF)
    hdr = bytearray(b"GIF89a")
    hdr.extend((16).to_bytes(2, "little"))
    hdr.extend((16).to_bytes(2, "little"))
    hdr.extend([0x81, 0, 0]) # GCT present, 4 colors
    hdr.extend([15, 23, 42, 200, 150, 58, 56, 189, 248, 248, 250, 252])
    hdr.extend([0x2C, 0, 0, 0, 0, 16, 0, 16, 0, 0, min_cs])
    for off in range(0, len(lzw), 255):
        blk = lzw[off:off + 255]
        hdr.append(len(blk))
        hdr.extend(blk)
    hdr.append(0)
    hdr.append(0x3B)
    return bytes(hdr)

GIF_BYTES = make_gif_16x16()

INDEX_HTML = (
    "<!doctype html><html><head><title>Dira 2.5 Test</title><style>"
    ":root { --card-bg: #1e293b; --accent: #f2c14e; --gap: 10px; }"
    "body { background: #0f172a; color: #f8fafc; font-family: sans-serif; }"
    ".wrap { width: calc(100% - 16px); }"
    ".grid { display: grid; grid-template-columns: repeat(3, 1fr); gap: var(--gap); }"
    ".card { background: var(--card-bg); color: #e2e8f0; border: 1px solid #334155; padding: 8px; }"
    ".card:hover { background: #334155; color: var(--accent); }"
    "@media (min-width: 300px) { .card { padding: 10px; } }"
    "</style></head><body><div class=\"wrap\">"
    "<h1>Dira 2.5 Web Engine</h1>"
    "<div class=\"grid\">"
    "<div class=\"card\">Card One</div>"
    "<div class=\"card\">Card Two</div>"
    "<div class=\"card\">Card Three</div>"
    "</div>"
    "<p><svg width=\"40\" height=\"40\" viewBox=\"0 0 40 40\">"
    "<rect x=\"2\" y=\"2\" width=\"36\" height=\"36\" rx=\"6\" fill=\"#C8963A\"/>"
    "<circle cx=\"20\" cy=\"20\" r=\"9\" fill=\"#0F172A\"/>"
    "<path d=\"M15 20 L19 24 L26 16\" stroke=\"#F8FAFC\" stroke-width=\"3\" fill=\"none\"/>"
    "</svg>"
    "<img src=\"/badge.gif\" width=\"16\" height=\"16\" alt=\"gif\"></p>"
    "<form action=\"/submit\" method=\"post\">"
    "<input type=\"text\" name=\"msg\" value=\"jambo\">"
    "<button type=\"submit\">Send</button>"
    "</form></div></body></html>"
).encode("utf-8")

class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, fmt, *args):
        pass
    def _send(self, code, msg, ctype, body, encoding="identity", extra_headers=None):
        if encoding == "gzip":
            payload = gzip.compress(body)
        elif encoding == "deflate":
            payload = zlib.compress(body)
        else:
            payload = body
        self.send_response(code, msg)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(payload)))
        self.send_header("Connection", "close")
        if encoding != "identity":
            self.send_header("Content-Encoding", encoding)
        if extra_headers:
            for k, v in extra_headers:
                self.send_header(k, v)
        self.end_headers()
        self.wfile.write(payload)

    def do_GET(self):
        ck = self.headers.get("Cookie", "")
        if self.path == "/":
            self._send(
                200, "OK", "text/html; charset=utf-8", INDEX_HTML, encoding="gzip",
                extra_headers=[
                    ("Set-Cookie", "sid=w18ok; Path=/; HttpOnly"),
                    ("Set-Cookie", "bad=1; Domain=evil.org; Path=/"),
                ],
            )
        elif self.path == "/badge.gif":
            if "sid=w18ok" in ck and "bad=" not in ck:
                LOG.write("SERVER_GIF_COOKIE_CLEAN=1\n")
            self._send(200, "OK", "image/gif", GIF_BYTES)
        elif self.path == "/login":
            self._send(
                302, "Found", "text/html", b"redirecting",
                extra_headers=[
                    ("Location", "/check"),
                    ("Set-Cookie", "hop=ok; Path=/"),
                ],
            )
        elif self.path == "/check":
            if "hop=ok" in ck:
                LOG.write("SERVER_CHECK_COOKIE_OK=1\n")
            self._send(
                200, "OK", "text/html; charset=utf-8",
                b"<h1>Cookie Check</h1><p>W18_DEFLATE_COOKIE_OK</p>",
                encoding="deflate",
            )
        else:
            self._send(404, "Not Found", "text/plain", b"not found")

    def do_POST(self):
        clen = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(clen).decode("utf-8", errors="replace")
        ck = self.headers.get("Cookie", "")
        if self.path == "/submit":
            if "jambo%21" in body or "jambo!" in body:
                LOG.write(f"SERVER_POST_OK=1 body={body}\n")
            if "sid=w18ok" in ck and "bad=" not in ck:
                LOG.write(f"SERVER_POST_COOKIE_CLEAN=1 cookie={ck}\n")
            resp_html = f"<html><head><title>Submitted {body}</title></head><body><h1>W18_POST_GZIP_OK</h1><p>{body}</p></body></html>".encode("utf-8")
            self._send(200, "OK", "text/html; charset=utf-8", resp_html, encoding="gzip")
        else:
            self._send(404, "Not Found", "text/plain", b"not found")

class Srv(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True

srv = Srv(("127.0.0.1", PORT), Handler)
LOG.write(f"LISTENING:{PORT}\n")
srv.serve_forever()
PYSRV
SPID=$!
trap 'kill $SPID 2> /dev/null || true' EXIT
for _ in $(seq 50); do grep -q "LISTENING:$PORT" "$W/server.log" 2> /dev/null && break; sleep 0.1; done
grep -q "LISTENING:$PORT" "$W/server.log" || { echo "PC DIRA25 TEST FAILED (harness: test server did not start)"; cat "$W/http_srv.err"; exit 1; }

qemu-system-aarch64 -M virt -m 256M -display none \
    -fw_cfg name=opt/afrisovera/test-grants,string=1 \
    -netdev user,id=n0 -device virtio-net-device,netdev=n0 \
    -serial "tcp:127.0.0.1:$SER_PORT,server,nowait" \
    -qmp "tcp:127.0.0.1:$QMP_PORT,server,nowait" &
QPID=$!

timeout 240 $PY -u scripts/lib/cell-keys.py "$SER_PORT" "$QMP_PORT" "$W" \
    "dira text web2 http://10.0.2.2:$PORT/" \
    "dira text web2 http://10.0.2.2:$PORT/login" \
    "gui" "desk mode pointer" \
    "&dira http://10.0.2.2:$PORT/" "@[dira25] assets" "~1.0" "!grid" \
    ":14" "@[dira25] tab new=1 total=2" "~0.4" \
    ":5b" "@[dira25] tab select=0 total=2" "~0.4" \
    ":5d" "@[dira25] tab select=1 total=2" "~0.4" \
    ":17" "@[dira25] tab close=1 total=1" "~0.4" \
    ":09" "~0.3" ":21" "~0.3" ":0d" "@/submit: 200 OK" "~0.8" "!submitted" \
    ":71" "=" \
    "desk verify" \
    "mem" > "$W/serial.log" 2>&1
RC=$?
kill "$QPID" "$SPID" 2> /dev/null
wait "$QPID" 2> /dev/null || true

grep -aE '^\[dira\]|^\[dira25\]|^\[desk\]|^dira: |W18_|PANIC|panicked' "$W/serial.log" | sed 's/^/  | /' | head -60
cat "$W/server.log" | sed 's/^/  srv | /'
if [ "$RC" -ne 0 ]; then
    echo "  harness timeout/error rc=$RC (logs in $W)"
    echo "PC DIRA25 TEST FAILED"
    exit 1
fi

echo "  --- grading ---"
if grade "$W/serial.log" "$W/server.log" && [ -s "$W/grid.png" ] && [ -s "$W/submitted.png" ]; then
    echo "  screenshots: $W/grid.png $W/submitted.png"
    rm -rf "$W"
    echo "PC DIRA25 TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC DIRA25 TEST FAILED"
exit 1
