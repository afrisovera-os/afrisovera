#!/usr/bin/env bash
# pc-afriwall: end-to-end Wave 11A AfriWall SC-10a verification on the PC kernel.
#
# Verifies:
#   - scripts/afriwall-peer.py --selftest (offline wire builder/parser check)
#   - Boot 0: 16 MiB NVMe formatted with AFRIVFS2 (v1())
#   - Boot 1 (test-grants + NVMe v1() + virtio-net socket wire):
#       * afriwall status initially disabled (0 B conntrack allocated)
#       * afriwall enable (fail-closed RNG SipHash key, 4096-entry lazy conntrack)
#       * afriwall selftest (SipHash KAT, 802.1Q/QinQ/tiny-frag, BCP 38, >4096 O(1) eviction,
#         SNAT/DNAT/Hairpin NAT 192.168.50.1, PassLocal, UDP 0xFFFF fold, ttl<=1, CGNAT bit 4)
#       * afrihost concurrent :80 & udp:53 through enabled AfriWall
#       * live wire default-deny on closed ports (22, 443, 8080, udp:161, udp:1900)
#       * live wire BCP 38 Martian drops + nested QinQ + RFC 1858 tiny fragment
#       * live wire /24 rate-limit -> stateless SipHash SYN-cookie 3-way handshake -> HTTP 200 OK
#       * live wire multi-/24 flood burst + post-flood HTTP 200 OK & DNS A AA=1 RCODE=0
#       * clean Ctrl+C exit (0/0/0 sockets, frames0 == frames1, max tick gap <= 50000 us)
#       * afriwall egresstest (ring-3 Offline, LanOnly denying 100.64.1.1 & 93.184.216.34,
#         AllowlistCidrs, FullWan allowing 100.64.1.1 CGNAT bit 4 & 93.184.216.34 WAN)
#       * afriwall disable frees conntrack cleanly
#   - Boot 2 (no test-grants): afriwall egresstest refused cleanly
set -u
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"

echo "== pc-afriwall: stateful firewall, NAT, CGNAT bit 4, and EgressPolicy =="
$PY scripts/afriwall-peer.py --selftest || { echo "PC AFRIWALL TEST FAILED (peer selftest)"; exit 1; }

W="$(mktemp -d "$T/pc-afriwall.XXXXXX")"
BL="$(mktemp)"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
if [ ! -r "$PC_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    rm -f "$BL"
    rm -rf "$W"
    echo "PC AFRIWALL TEST FAILED (harness: $PC_EFI was not built)"
    exit 1
fi
rm -f "$BL"

export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"

IMG="$W/nvme.img"
head -c 16777216 /dev/zero > "$IMG"
NVME="-drive file=$IMG,if=none,format=raw,id=d0 -device nvme,serial=afriwall01,drive=d0"

clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//'; }

echo "  --- boot 0: format AFRIVFS2 on 16 MiB NVMe ---"
qemu-system-aarch64 -M virt -m 256M -display none $NVME \
    -serial "tcp:127.0.0.1:6320,server,nowait" -qmp "tcp:127.0.0.1:6321,server,nowait" &
QPID=$!
timeout 120 $PY -u scripts/lib/cell-keys.py 6320 6321 "$W" "claimdisk nvme" "vfsformat v1" > "$W/b0a.log" 2>&1
kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null
CODE="$(clean "$W/b0a.log" | sed -n 's/^vfsformat: to go ahead, type: vfsformat v1 yes \([0-9]*\)$/\1/p' | head -1)"
if [ -z "$CODE" ]; then
    clean "$W/b0a.log" | tail -25
    rm -f "$IMG"
    echo "PC AFRIWALL TEST FAILED (vfsformat v1 gave no code)"
    exit 1
fi
qemu-system-aarch64 -M virt -m 256M -display none $NVME \
    -serial "tcp:127.0.0.1:6320,server,nowait" -qmp "tcp:127.0.0.1:6321,server,nowait" &
QPID=$!
timeout 120 $PY -u scripts/lib/cell-keys.py 6320 6321 "$W" "vfsformat v1 yes $CODE" "sync" > "$W/b0b.log" 2>&1
kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null

echo "  --- boot 1: PC_CPU=max (RDRAND strong source) afriwall WAN/NAT/BCP38/SYN-cookie/EgressPolicy matrix ---"
PORTFILE="$W/wire.port"
GOFILE="$W/wire.go"
DONEFILE="$W/wire.done"
FAILFILE="$W/wire.fail"
PEERLOG="$W/peer.log"
PCAP="$W/afriwall.pcap"

$PY -u scripts/afriwall-peer.py "$PORTFILE" "$GOFILE" "$DONEFILE" "$FAILFILE" > "$PEERLOG" 2>&1 &
PEER_PID=$!
for _ in $(seq 1 40); do
    [ -s "$PORTFILE" ] && break
    sleep 0.1
done
WIRE_PORT="$(cat "$PORTFILE" 2> /dev/null)"
if [ -z "$WIRE_PORT" ]; then
    kill "$PEER_PID" 2> /dev/null
    rm -f "$IMG"
    echo "PC AFRIWALL TEST FAILED (harness: wire peer never bound port)"
    exit 1
fi

PC_CPU=max qemu-system-aarch64 -M virt -m 256M -display none \
    -fw_cfg name=opt/afrisovera/test-grants,string=1 \
    $NVME \
    -netdev "socket,id=n0,connect=127.0.0.1:$WIRE_PORT" -device virtio-net-device,netdev=n0 \
    -object "filter-dump,id=f0,netdev=n0,file=$PCAP" \
    -serial "tcp:127.0.0.1:6322,server,nowait" -qmp "tcp:127.0.0.1:6323,server,nowait" &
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

s = sd.connect_serial(6322, ceiling=120)
buf = bytearray()
drain_to(s, buf, sd.PROMPT, timeout=120)
buf.clear()

def run_cmd(cmd, wait_for=sd.PROMPT, timeout=60):
    s.sendall(cmd.encode() + b"\n")
    out = drain_to(s, buf, wait_for, timeout=timeout)
    print(out.decode(errors="replace"), end="", flush=True)
    return out

run_cmd("afrihostseed", sd.PROMPT, 30)
run_cmd("afriwall status", sd.PROMPT, 20)
run_cmd("afriwall enable", sd.PROMPT, 20)
run_cmd("afriwall selftest", sd.PROMPT, 45)
run_cmd("afriwall rotate", sd.PROMPT, 20)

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

s.sendall(b"\x03")
tail = drain_to(s, buf, sd.PROMPT, timeout=30)
print(tail.decode(errors="replace"), end="", flush=True)
run_cmd("afriwall status", sd.PROMPT, 20)
run_cmd("afriwall egresstest", sd.PROMPT, 60)
run_cmd("afriwall disable", sd.PROMPT, 20)
run_cmd("afriwall status", sd.PROMPT, 20)
s.close()
PYDRV

kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null
kill "$PEER_PID" 2> /dev/null
wait "$PEER_PID" 2> /dev/null
PEER_RC=$?

echo "  --- boot 2: PC_CPU=qemu64 (no strong source, no test-grants) fail-closed checks ---"
PC_CPU=qemu64 qemu-system-aarch64 -M virt -m 256M -display none \
    -serial "tcp:127.0.0.1:6324,server,nowait" -qmp "tcp:127.0.0.1:6325,server,nowait" &
QPID=$!
timeout 90 $PY -u scripts/lib/cell-keys.py 6324 6325 "$W" "afriwall enable" "afriwall egresstest" > "$W/boot2.log" 2>&1
kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null

S1="$(clean "$W/boot1.log")"
S2="$(clean "$W/boot2.log")"
echo "  --- peer output (rc=$PEER_RC) ---"
sed 's/^/  | /' "$PEERLOG" | tail -30
echo "  --- guest output ---"
grep -aE '^\[afriwall\]|^\[afrihost\]|^\[net\]' <<< "$S1" | sed 's/^/  | /' | head -50

fail=0
_f() { echo "  FAIL: $1"; fail=1; }
[ -f "$DONEFILE" ] || _f "afriwall-peer did not write done marker (rc=$PEER_RC)"
[ ! -f "$FAILFILE" ] || _f "afriwall-peer reported failure: $(cat "$FAILFILE")"
grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$S1" && _f "the kernel panicked in boot 1"
grep -aq '\[afriwall\] status: disabled (conntrack 0 B allocated)' <<< "$S1" || _f "afriwall was not disabled before enable and after disable"
grep -aq '\[afriwall\] enabled .*conntrack 4096' <<< "$S1" || _f "afriwall did not enable cleanly"
grep -aq '\[afriwall\] selftest: PASS' <<< "$S1" || _f "afriwall selftest failed"
grep -aq '\[afriwall\] SYN-cookie key rotated' <<< "$S1" || _f "afriwall key rotation failed"
grep -aqE '^\[afrihost\] 2 ended; sockets open 0/0/0; frames in use ([0-9]+) before and \1 after \(ok\)$' <<< "$S1" \
    || _f "sockets or frames leaked on afrihost exit"
GAP="$(grep -aoE '^\[afrihost\] max tick gap: [0-9]+ us$' <<< "$S1" | grep -oE '[0-9]+' | head -1)"
if [ -z "$GAP" ]; then
    _f "missing '[afrihost] max tick gap: <N> us' line"
elif [ "$GAP" -gt 50000 ]; then
    _f "max tick gap during afrihost was $GAP us (over 50 ms)"
else
    echo "  graded: max tick gap ${GAP} us (<= 50000 us)"
fi
grep -aqE '^\[afriwall\] pkts: .* syn_cookies=[1-9][0-9]*/[1-9][0-9]*' <<< "$S1" \
    || _f "SYN-cookie challenge/verify counters did not advance on live wire"
grep -aqE '^\[afriwall\] drops: bcp38=[1-9][0-9]* deny=[1-9][0-9]* .* malformed=[1-9][0-9]*' <<< "$S1" \
    || _f "live wire drops (bcp38/deny/malformed) did not record"
grep -aq '\[net\] P[0-9]* dial 100\.64\.1\.1:80 (carrier nat): refused' <<< "$S1" \
    || _f "LanOnly/Offline did not refuse CGNAT 100.64.1.1:80 (carrier nat)"
grep -aq '\[net\] P[0-9]* dial 93\.184\.216\.34:80 (public): refused' <<< "$S1" \
    || _f "LanOnly/Offline did not refuse WAN 93.184.216.34:80"
grep -aqE '^\[net\] P[0-9]* dial 100\.64\.1\.1:80 \(carrier nat\)$' <<< "$S1" \
    || _f "AllowlistCidrs/FullWan did not allow CGNAT 100.64.1.1:80"
grep -aqE '^\[net\] P[0-9]* dial 93\.184\.216\.34:80 \(public\)$' <<< "$S1" \
    || _f "FullWan did not allow WAN 93.184.216.34:80"
grep -aqE '^\[P[0-9]+\] 0x[0-9]+$' <<< "$S1" \
    || _f "egresstest never completed an allowed TCP handshake (0x0/0x1 handle)"
grep -aqE '^\[afriwall\] egresstest: DONE ended=4 frames ([0-9]+)->\1 \(ok\)$' <<< "$S1" \
    || _f "afriwall egresstest leaked frames or failed"
grep -aq '\[afriwall\] enable refused: RNG NoStrongSource (fail-closed)' <<< "$S2" || _f "boot 2: afriwall did not fail closed without strong RNG source"
grep -aq '\[afriwall\] egresstest refused' <<< "$S2" || _f "boot 2: egresstest was not refused without test-grants"
[ -s "$PCAP" ] || _f "pcap capture missing"

rm -f "$IMG"
if [ "$fail" -eq 0 ]; then
    rm -rf "$W"
    echo "PC AFRIWALL TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC AFRIWALL TEST FAILED"
exit 1
