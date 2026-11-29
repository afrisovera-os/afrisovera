#!/usr/bin/env bash
# pc-afrihost: end-to-end Wave 10A AfriHost SC-8a verification on the PC kernel.
#
# Verifies:
#   - scripts/afrihost-peer.py --selftest (offline wire builder/parser check)
#   - userland/afri-httpd and userland/afri-dns compiled cleanly for ring 3 and <= 1024 KiB
#   - Boot 0: 16 MiB NVMe formatted with AFRIVFS2 (v1())
#   - Boot 1 (test-grants + NVMe v1() + virtio-net socket wire):
#       * afrihostseed populates /srv/www, /srv/acme-challenge, /etc/afrihost/zones
#       * afrihost spawns ring-3 afri-httpd (:80) and afri-dns (udp:53) concurrently
#       * capability isolation: both daemons receive E_PERM on outbound tcp_dial/dns_a and unauthorized ports
#       * HTTP/1.1 GET /, HEAD /index.html, keep-alive 12 KiB chunked.bin (read_at_uncached), ACME HTTP-01
#       * refusal of traversal (/../, /%2e%2e/, /%252e%252e/, /\), dotfiles (/.env, /.git/config, /.well-known/secret),
#         invalid ACME tokens, directory KIND_FILE check (/subdir -> 404), TE+CL smuggling (400), TE (501), POST (405)
#       * concurrent DNS A, AAAA, _acme-challenge TXT (AA=1, RA=0), NXDOMAIN (RCODE=3), out-of-zone REFUSED (RCODE=5), FORMERR (RCODE=1)
#       * slowloris 5,000 ms header deadline -> 408 Request Timeout while DNS remains responsive
#       * clean Ctrl+C exit: 0/0/0 sockets open, frames before == after, zero kernel panics
#   - Boot 2 (no test-grants): afrihostseed refused cleanly
set -u
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"

echo "== pc-afrihost: ring-3 HTTP/1.1, ACME HTTP-01, and authoritative-only DNS =="
$PY scripts/afrihost-peer.py --selftest || { echo "PC AFRIHOST TEST FAILED (peer selftest)"; exit 1; }

W="$(mktemp -d "$T/pc-afrihost.XXXXXX")"
if ! bash scripts/build-afrihost.sh "$W/bins"; then
    rm -rf "$W"
    echo "PC AFRIHOST TEST FAILED (build-afrihost)"
    exit 1
fi
for bin in afri-httpd-x86_64.bin afri-dns-x86_64.bin; do
    if ! cmp -s "$W/bins/$bin" "kernel/src/pc/$bin"; then
        echo "  FAIL: kernel/src/pc/$bin differs from freshly built $W/bins/$bin (run scripts/build-afrihost.sh)"
        sha256sum "$W/bins/$bin" "kernel/src/pc/$bin" || true
        echo "  rebuilt files kept in $W"
        echo "PC AFRIHOST TEST FAILED (bin reproducibility)"
        exit 1
    fi
done
echo "  repro check: kernel/src/pc/afri-httpd-x86_64.bin and afri-dns-x86_64.bin match source build"

BL="$(mktemp)"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
if [ ! -r "$PC_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    rm -f "$BL"
    rm -rf "$W"
    echo "PC AFRIHOST TEST FAILED (harness: $PC_EFI was not built)"
    exit 1
fi
rm -f "$BL"

export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"

IMG="$W/nvme.img"
head -c 16777216 /dev/zero > "$IMG"
NVME="-drive file=$IMG,if=none,format=raw,id=d0 -device nvme,serial=afrihost01,drive=d0"

clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//'; }

echo "  --- boot 0: format AFRIVFS2 on 16 MiB NVMe ---"
qemu-system-aarch64 -M virt -m 256M -display none $NVME \
    -serial "tcp:127.0.0.1:6310,server,nowait" -qmp "tcp:127.0.0.1:6311,server,nowait" &
QPID=$!
timeout 120 $PY -u scripts/lib/cell-keys.py 6310 6311 "$W" "claimdisk nvme" "vfsformat v1" > "$W/b0a.log" 2>&1
kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null
CODE="$(clean "$W/b0a.log" | sed -n 's/^vfsformat: to go ahead, type: vfsformat v1 yes \([0-9]*\)$/\1/p' | head -1)"
if [ -z "$CODE" ]; then
    clean "$W/b0a.log" | tail -25
    rm -f "$IMG"
    echo "PC AFRIHOST TEST FAILED (vfsformat v1 gave no code)"
    exit 1
fi
qemu-system-aarch64 -M virt -m 256M -display none $NVME \
    -serial "tcp:127.0.0.1:6310,server,nowait" -qmp "tcp:127.0.0.1:6311,server,nowait" &
QPID=$!
timeout 120 $PY -u scripts/lib/cell-keys.py 6310 6311 "$W" "vfsformat v1 yes $CODE" "sync" > "$W/b0b.log" 2>&1
kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null

echo "  --- boot 1: afrihost ring-3 HTTP + DNS wire matrix ---"
PORTFILE="$W/wire.port"
GOFILE="$W/wire.go"
DONEFILE="$W/wire.done"
FAILFILE="$W/wire.fail"
PEERLOG="$W/peer.log"
PCAP="$W/afrihost.pcap"

$PY -u scripts/afrihost-peer.py "$PORTFILE" "$GOFILE" "$DONEFILE" "$FAILFILE" > "$PEERLOG" 2>&1 &
PEER_PID=$!
for _ in $(seq 1 40); do
    [ -s "$PORTFILE" ] && break
    sleep 0.1
done
WIRE_PORT="$(cat "$PORTFILE" 2> /dev/null)"
if [ -z "$WIRE_PORT" ]; then
    kill "$PEER_PID" 2> /dev/null
    rm -f "$IMG"
    echo "PC AFRIHOST TEST FAILED (harness: wire peer never bound port)"
    exit 1
fi

qemu-system-aarch64 -M virt -m 256M -display none \
    -fw_cfg name=opt/afrisovera/test-grants,string=1 \
    $NVME \
    -netdev "socket,id=n0,connect=127.0.0.1:$WIRE_PORT" -device virtio-net-device,netdev=n0 \
    -object "filter-dump,id=f0,netdev=n0,file=$PCAP" \
    -serial "tcp:127.0.0.1:6312,server,nowait" -qmp "tcp:127.0.0.1:6313,server,nowait" &
QPID=$!

timeout 180 $PY - "$W" "$GOFILE" "$DONEFILE" "$FAILFILE" > "$W/boot1.log" 2>&1 << 'PYDRV'
import importlib.util, os, socket, sys, time

W, gofile, donefile, failfile = sys.argv[1:5]
spec = importlib.util.spec_from_file_location("shell_demo", os.path.join("scripts", "shell-demo.py"))
sd = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sd)

def drain_to(sock, buf, target, timeout=60):
    deadline = time.time() + timeout
    while True:
        idx = buf.find(target)
        if idx >= 0:
            end = idx + len(target)
            out = bytes(buf[:end])
            del buf[:end]
            return out
        left = deadline - time.time()
        if left <= 0:
            raise TimeoutError(f"timed out waiting for {target!r}; tail={bytes(buf[-200:])!r}")
        sock.settimeout(left)
        chunk = sock.recv(4096)
        if not chunk:
            raise EOFError(f"serial closed waiting for {target!r}; tail={bytes(buf[-200:])!r}")
        buf.extend(chunk)

s = sd.connect_serial(6312, ceiling=120)
buf = bytearray()
drain_to(s, buf, sd.PROMPT, timeout=120)
buf.clear()

def run_cmd(cmd, wait_for=sd.PROMPT, timeout=60):
    s.sendall(cmd.encode() + b"\n")
    out = drain_to(s, buf, wait_for, timeout=timeout)
    print(out.decode(errors="replace"), end="", flush=True)
    return out

run_cmd("afrihostseed", sd.PROMPT, 30)
s.sendall(b"afrihost\n")

acc = bytearray()
deadline = time.time() + 45
ready_http = False
ready_dns = False
while time.time() < deadline:
    s.settimeout(max(0.1, deadline - time.time()))
    chunk = s.recv(4096)
    if not chunk:
        break
    acc.extend(chunk)
    print(chunk.decode(errors="replace"), end="", flush=True)
    if b"[afri-httpd] listening :80" in acc:
        ready_http = True
    if b"[afri-dns] listening udp:53" in acc:
        ready_dns = True
    if ready_http and ready_dns:
        break

if not (ready_http and ready_dns):
    raise RuntimeError("daemons did not become ready")

with open(gofile, "w") as f:
    f.write("go\n")

wait_end = time.time() + 90
while time.time() < wait_end:
    if os.path.exists(donefile) or os.path.exists(failfile):
        break
    s.settimeout(0.2)
    try:
        chunk = s.recv(4096)
        if chunk:
            print(chunk.decode(errors="replace"), end="", flush=True)
    except socket.timeout:
        pass

# Send Ctrl+C (0x03) to stop both daemons cleanly and return to shell prompt.
s.sendall(b"\x03")
tail = drain_to(s, buf, sd.PROMPT, timeout=30)
print(tail.decode(errors="replace"), end="", flush=True)
run_cmd("mem", sd.PROMPT, 20)
run_cmd("df", sd.PROMPT, 20)
s.close()
PYDRV

kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null
wait "$PEER_PID" 2> /dev/null
PEER_RC=$?

echo "  --- boot 2: afrihostseed refused without test-grants ---"
qemu-system-aarch64 -M virt -m 256M -display none \
    -serial "tcp:127.0.0.1:6314,server,nowait" -qmp "tcp:127.0.0.1:6315,server,nowait" &
QPID=$!
timeout 90 $PY -u scripts/lib/cell-keys.py 6314 6315 "$W" "afrihostseed" > "$W/boot2.log" 2>&1
kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null

S1="$(clean "$W/boot1.log")"
S2="$(clean "$W/boot2.log")"
echo "  --- peer output (rc=$PEER_RC) ---"
sed 's/^/  | /' "$PEERLOG" | tail -30
echo "  --- guest output ---"
grep -aE '^\[afri|^\[vfs\]|\[afrihost\]|heap:' <<< "$S1" | sed 's/^/  | /' | head -30

fail=0
_f() { echo "  FAIL: $1"; fail=1; }
[ "$PEER_RC" -eq 0 ] || _f "afrihost-peer exited $PEER_RC"
[ -f "$DONEFILE" ] || _f "afrihost-peer did not write done marker"
[ ! -f "$FAILFILE" ] || _f "afrihost-peer reported failure: $(cat "$FAILFILE")"
grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$S1" && _f "the kernel panicked in boot 1"
grep -aq '\[afrihost\] seeded v1' <<< "$S1" || _f "afrihostseed did not seed v1 volume"
grep -aq '\[afri-httpd\] outbound dial refused E_PERM' <<< "$S1" || _f "afri-httpd did not prove outbound E_PERM"
grep -aq '\[afri-dns\] outbound dial refused E_PERM' <<< "$S1" || _f "afri-dns did not prove outbound E_PERM"
grep -aq '\[afri-httpd\] exit 0' <<< "$S1" || _f "afri-httpd did not exit 0 cleanly"
grep -aq '\[afri-dns\] exit 0' <<< "$S1" || _f "afri-dns did not exit 0 cleanly"
grep -aqE '^\[afrihost\] 2 ended; sockets open 0/0/0; frames in use ([0-9]+) before and \1 after \(ok\)$' <<< "$S1" \
    || _f "sockets or frames leaked on afrihost exit"
GAP="$(grep -aoE '^\[afrihost\] max tick gap: [0-9]+ us$' <<< "$S1" | grep -oE '[0-9]+' | head -1)"
if [ -z "$GAP" ]; then
    _f "missing '[afrihost] max tick gap: <N> us' line"
elif [ "$GAP" -gt 50000 ]; then
    _f "max tick gap during afrihost was $GAP us (over 50 ms: interrupts masked during server wait)"
else
    echo "  graded: max tick gap ${GAP} us (<= 50000 us)"
fi
grep -aq '\[afrihost\] seed refused' <<< "$S2" || _f "boot 2: afrihostseed was not refused without test-grants"
[ -s "$PCAP" ] || _f "pcap capture missing"

rm -f "$IMG"
if [ "$fail" -eq 0 ]; then
    rm -rf "$W"
    echo "PC AFRIHOST TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC AFRIHOST TEST FAILED"
exit 1
