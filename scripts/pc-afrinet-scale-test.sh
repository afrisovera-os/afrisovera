#!/usr/bin/env bash
# pc-afrinet-scale: end-to-end Wave 11B SC-10b-net verification on the PC kernel.
#
# Verifies:
#   - scripts/afrinet-scale-peer.py --selftest (offline wire builder/checksum check)
#   - Boot 0: 16 MiB NVMe formatted with AFRIVFS2 (v1())
#   - Boot 1 (test-grants + NVMe v1() + multi-NIC virtio-net + e1000e + rtl8139):
#       * [NicSlot; 8] enumerates 3 NICs (eth0 virtio-pci, eth1 e1000, eth2 rtl) with distinct MACs & zones
#       * lsrtl selftest PASS (RTL8125/8126 16-byte Desc, TPPOLL=0x90, IMR_V2=0x38, ISR_V2=0x3C)
#       * afrinet sqm sattest PASS (RFC 8290 sparse boost, fattest-flow drop, CoDel drop, 0 leaks)
#       * Live two-NIC L3 SNAT/un-NAT forwarding across eth1 (e1000e) <-> eth0 (virtio-net-pci)
#         through AfriWall + afri-sqm with decremented TTL (64->63) & valid checksums
#       * Concurrent 4-socket S3 multi-socket client (Grant::NetMulti) + afri-httpd (:80) + afri-dns (:53)
#         through Single-Pass NET_RX_USED RX Demuxer: 0/0/0 server leaks, s3_open=0, ring_ok=true,
#         frames0 == frames1, max tick gap <= 50000 us
#   - Boot 2 (no test-grants): afrinet demuxtest & afrinet hosttest refused cleanly
set -u
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"

echo "== pc-afrinet-scale: multi-NIC [NicSlot; 8], S3 single-pass RX demux, RTL8125/8126, afri-sqm =="
$PY scripts/afrinet-scale-peer.py --selftest || { echo "PC AFRINET SCALE TEST FAILED (peer selftest)"; exit 1; }

W="$(mktemp -d "$T/pc-afrinet-scale.XXXXXX")"
BL="$(mktemp)"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
if [ ! -r "$PC_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    rm -f "$BL"
    rm -rf "$W"
    echo "PC AFRINET SCALE TEST FAILED (harness: $PC_EFI was not built)"
    exit 1
fi
rm -f "$BL"

export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"

IMG="$W/nvme.img"
head -c 16777216 /dev/zero > "$IMG"
NVME="-drive file=$IMG,if=none,format=raw,id=d0 -device nvme,serial=afrinet01,drive=d0"

clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//'; }

echo "  --- boot 0: format AFRIVFS2 on 16 MiB NVMe ---"
qemu-system-aarch64 -M virt -m 256M -display none $NVME \
    -serial "tcp:127.0.0.1:6340,server,nowait" -qmp "tcp:127.0.0.1:6341,server,nowait" &
QPID=$!
timeout 120 $PY -u scripts/lib/cell-keys.py 6340 6341 "$W" "claimdisk nvme" "vfsformat v1" > "$W/b0a.log" 2>&1
kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null
CODE="$(clean "$W/b0a.log" | sed -n 's/^vfsformat: to go ahead, type: vfsformat v1 yes \([0-9]*\)$/\1/p' | head -1)"
if [ -z "$CODE" ]; then
    clean "$W/b0a.log" | tail -25
    rm -f "$IMG"
    rm -rf "$W"
    echo "PC AFRINET SCALE TEST FAILED (vfsformat v1 gave no code)"
    exit 1
fi
qemu-system-aarch64 -M virt -m 256M -display none $NVME \
    -serial "tcp:127.0.0.1:6340,server,nowait" -qmp "tcp:127.0.0.1:6341,server,nowait" &
QPID=$!
timeout 120 $PY -u scripts/lib/cell-keys.py 6340 6341 "$W" "vfsformat v1 yes $CODE" "sync" > "$W/b0b.log" 2>&1
kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null

echo "  --- boot 1: multi-NIC (virtio-net + e1000e + rtl8139) + S3 RX demux + NAT + SQM ---"
PORTFILE="$W/wire.port"
GONAT="$W/nat.go"
DONENAT="$W/nat.done"
GOHOST="$W/host.go"
DONEFILE="$W/all.done"
FAILFILE="$W/all.fail"
PEERLOG="$W/peer.log"

$PY -u scripts/afrinet-scale-peer.py "$PORTFILE" "$GONAT" "$DONENAT" "$GOHOST" "$DONEFILE" "$FAILFILE" > "$PEERLOG" 2>&1 &
PEER_PID=$!
for _ in $(seq 1 40); do
    [ -s "$PORTFILE" ] && break
    sleep 0.1
done
read -r WAN_PORT LAN_PORT < "$PORTFILE" 2> /dev/null || true
if [ -z "${WAN_PORT:-}" ] || [ -z "${LAN_PORT:-}" ]; then
    kill "$PEER_PID" 2> /dev/null
    rm -f "$IMG"
    rm -rf "$W"
    echo "PC AFRINET SCALE TEST FAILED (harness: wire peer never bound ports)"
    exit 1
fi

PC_CPU=max qemu-system-aarch64 -M virt -m 256M -display none \
    -fw_cfg name=opt/afrisovera/test-grants,string=1 \
    $NVME \
    -netdev "socket,id=n0,connect=127.0.0.1:$WAN_PORT" -device virtio-net-device,netdev=n0,mac=52:54:00:12:00:01 \
    -netdev "socket,id=n1,connect=127.0.0.1:$LAN_PORT" -device e1000e,netdev=n1,mac=52:54:00:12:00:02 \
    -netdev "user,id=n2" -device rtl8139,netdev=n2,mac=52:54:00:12:00:03 \
    -serial "tcp:127.0.0.1:6342,server,nowait" -qmp "tcp:127.0.0.1:6343,server,nowait" &
QPID=$!

timeout 210 $PY - "$W" "$GONAT" "$DONENAT" "$GOHOST" "$DONEFILE" "$FAILFILE" > "$W/boot1.log" 2>&1 << 'PYDRV'
import importlib.util, os, socket, sys, time

W, gonat, donenat, gohost, donefile, failfile = sys.argv[1:7]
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

s = sd.connect_serial(6342, ceiling=120)
buf = bytearray()
drain_to(s, buf, sd.PROMPT, timeout=120)
buf.clear()

def run_cmd(cmd, wait_for=sd.PROMPT, timeout=60):
    s.sendall(cmd.encode() + b"\n")
    out = drain_to(s, buf, wait_for, timeout=timeout)
    print(out.decode(errors="replace"), end="", flush=True)
    return out

run_cmd("afrihostseed", sd.PROMPT, 30)
run_cmd("afrinet status", sd.PROMPT, 20)
run_cmd("hwscan", sd.PROMPT, 30)
run_cmd("lsrtl selftest", sd.PROMPT, 20)
run_cmd("afrinet sqm sattest", sd.PROMPT, 30)
run_cmd("afrinet ip eth0 203.0.113.10 255.255.255.0 203.0.113.1", sd.PROMPT, 20)
run_cmd("afrinet zone eth0 wan", sd.PROMPT, 20)
run_cmd("afrinet ip eth1 192.168.50.1 255.255.255.0", sd.PROMPT, 20)
run_cmd("afrinet zone eth1 lan", sd.PROMPT, 20)
run_cmd("afrinet zone eth2 dmz", sd.PROMPT, 20)
run_cmd("afriwall enable", sd.PROMPT, 20)
run_cmd("afrinet sqm enable 64 1024", sd.PROMPT, 20)
run_cmd("afrinet forward on", sd.PROMPT, 20)

with open(gonat, "w") as f:
    f.write("go\n")
s.sendall(b"afrinet pump 4000\n")
acc = bytearray()
end_nat = time.time() + 20
while time.time() < end_nat:
    if os.path.exists(donenat):
        s.sendall(b"\x03")
        break
    s.settimeout(0.15)
    try:
        chunk = s.recv(4096)
        if chunk:
            acc.extend(chunk)
            print(chunk.decode(errors="replace"), end="", flush=True)
    except socket.timeout:
        pass
if sd.PROMPT not in acc:
    buf.extend(acc)
    tail = drain_to(s, buf, sd.PROMPT, timeout=15)
    print(tail.decode(errors="replace"), end="", flush=True)

s.sendall(b"afrinet hosttest 198.51.100.2 8080\n")
acc_h = bytearray()
ready_http = False
ready_dns = False
wait_ready_end = time.time() + 45
while time.time() < wait_ready_end:
    s.settimeout(max(0.1, wait_ready_end - time.time()))
    chunk = s.recv(4096)
    if not chunk:
        break
    acc_h.extend(chunk)
    print(chunk.decode(errors="replace"), end="", flush=True)
    if b"[afri-httpd] listening :80" in acc_h:
        ready_http = True
    if b"[afri-dns] listening udp:53" in acc_h:
        ready_dns = True
    if ready_http and ready_dns:
        break
if not (ready_http and ready_dns):
    raise RuntimeError("afri-httpd / afri-dns did not start during hosttest")

with open(gohost, "w") as f:
    f.write("go\n")
wait_end = time.time() + 45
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

run_cmd("afrinet sqm status", sd.PROMPT, 20)
run_cmd("afrinet status", sd.PROMPT, 20)
run_cmd("afrinet sqm disable", sd.PROMPT, 20)
run_cmd("afriwall disable", sd.PROMPT, 20)
s.close()
PYDRV

kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null
kill "$PEER_PID" 2> /dev/null
wait "$PEER_PID" 2> /dev/null
PEER_RC=$?

echo "  --- boot 2: no test-grants refuses afrinet demuxtest and hosttest ---"
qemu-system-aarch64 -M virt -m 256M -display none \
    -serial "tcp:127.0.0.1:6344,server,nowait" -qmp "tcp:127.0.0.1:6345,server,nowait" &
QPID=$!
timeout 90 $PY -u scripts/lib/cell-keys.py 6344 6345 "$W" "afrinet demuxtest 198.51.100.2 8080" "afrinet hosttest 198.51.100.2 8080" > "$W/boot2.log" 2>&1
kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null

S1="$(clean "$W/boot1.log")"
S2="$(clean "$W/boot2.log")"
echo "  --- peer output (rc=$PEER_RC) ---"
sed 's/^/  | /' "$PEERLOG" | tail -30
echo "  --- guest output ---"
grep -aE '^\[afrinet\]|^\[afrisqm\]|^\[rtl\]|^\[net\]|^\[afrihost\]|eth[0-2]:' <<< "$S1" | sed 's/^/  | /' | head -50

fail=0
_f() { echo "  FAIL: $1"; fail=1; }
[ -f "$DONENAT" ] || _f "Phase 1 multi-NIC NAT forwarding did not finish"
[ -f "$DONEFILE" ] || _f "afrinet-scale-peer did not write done marker (rc=$PEER_RC)"
[ ! -f "$FAILFILE" ] || _f "afrinet-scale-peer reported failure: $(cat "$FAILFILE")"
grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$S1" && _f "the kernel panicked in boot 1"
grep -aqE '^\[afrinet\] nics=3 ' <<< "$S1" || _f "expected 3 enumerated NIC slots"
grep -aq 'eth0: virtio-pci .*52:54:00:12:00:01' <<< "$S1" || _f "eth0 virtio-pci MAC missing"
grep -aq 'eth1: e1000 .*52:54:00:12:00:02' <<< "$S1" || _f "eth1 e1000 MAC missing"
grep -aq 'eth2: rtl .*52:54:00:12:00:03' <<< "$S1" || _f "eth2 rtl MAC missing"
grep -aqE '^\[rtl\] selftest.*: PASS$' <<< "$S1" || _f "lsrtl selftest failed"
grep -aq '\[afrisqm\] sattest: PASS' <<< "$S1" || _f "afrinet sqm sattest failed"
grep -aqE '^\[afrinet\] hosttest: 3 ended; open 0/0/0; s3_open 0; ring_ok=true .* frames ([0-9]+)->\1 \(ok\)$' <<< "$S1" \
    || _f "concurrent S3+afrihost ring or socket/frame check failed"
GAP="$(grep -aoE '^\[afrihost\] max tick gap: [0-9]+ us$' <<< "$S1" | grep -oE '[0-9]+' | head -1)"
if [ -z "$GAP" ]; then
    _f "missing '[afrihost] max tick gap: <N> us'"
elif [ "$GAP" -gt 50000 ]; then
    _f "max tick gap was $GAP us (over 50000 us)"
else
    echo "  graded: max tick gap ${GAP} us (<= 50000 us)"
fi
grep -aqE '^\[afrisqm\] status: enabled .* enq=[1-9][0-9]* deq=[1-9][0-9]*' <<< "$S1" \
    || _f "afrisqm did not schedule live egress frames"
grep -aq '\[afrinet\] demuxtest refused' <<< "$S2" || _f "boot 2: demuxtest was not refused without test-grants"
grep -aq '\[afrinet\] hosttest refused' <<< "$S2" || _f "boot 2: hosttest was not refused without test-grants"

rm -f "$IMG"
if [ "$fail" -eq 0 ]; then
    rm -rf "$W"
    echo "PC AFRINET SCALE TEST PASSED"
    exit 0
fi
echo "  failures kept logs in $W"
echo "PC AFRINET SCALE TEST FAILED"
exit 1
