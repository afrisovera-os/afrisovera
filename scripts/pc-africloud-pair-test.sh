#!/usr/bin/env bash
# pc-africloud-pair: end-to-end Wave 15A Slice W15-1 (SC-2 AFR-0013) verification.
#
# Verifies:
#   - docs/spec/vectors/afr0013_vectors.py & scripts/africloud-pair-peer.py --selftest
#   - scripts/build-afrihost.sh reproducibility (cmp -s afri-pair-x86_64.bin, <= 256 KiB)
#   - Boot 0: 16 MiB NVMe disks formatted with AFRIVFS3 (v1())
#   - Boot 1 (wire-controls, eth0 WAN + eth1 LAN):
#       * africloud selftest: ClusterKeys/ClusterKeysWrite vfs_list E_PERM, ClusterKeys write E_PERM,
#         node.sk create-once + overwrite/delete/rename E_ROFS, .env E_INVAL, udp 0.0.0.0 E_PERM,
#         SYS_NET_LOCAL_IP (96), AfriWall :51821 LAN PassLocal vs WAN/Guest/IoT Drop, report_text masking
#       * Rotating 22-B UDP :51821 LAN beacons (0 cleartext, 0 WAN leakage), WAN/VLAN20/VLAN30 drops
#       * Control (i): active MITM h_A != h_B -> PAIR_REJECT + 5 s backoff (1 s retry refused before m2)
#       * Control (ii): 2 more wrong-code attempts -> 3/3 -> 300 s lockout + code wipe
#       * Clean Noise XX -> PAIR_ACK -> ClusterInfo -> Noise KK pinned peers.db + join_mode=off
#       * Control (iv): join_mode=off refuses Noise XX & unpaired stranger Noise KK before m2;
#         paired Noise KK ClusterPing/ClusterPong succeeds; 0/0/0 sockets, frames0==frames1, <= 50ms gap
#   - Boot 2 (cold reboot persistence on same NVMe):
#       * africloud status peers=1, paired :51821 beacon, Noise KK auth, Noise XX/stranger KK refused
#   - Leg 2 (dual-vm): 2 live QEMU VMs (VM-A pair + VM-B join) + Control (iii) stale & replayed beacons
#   - Boot 3 (no test-grants): africloud selftest & africloud seed refused cleanly
set -u
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"

echo "== pc-africloud-pair: SC-2 AFR-0013 One-Step Pairing, Rotating Beacons, & Confinement =="
$PY docs/spec/vectors/afr0013_vectors.py || { echo "PC AFRICLOUD PAIR TEST FAILED (vectors)"; exit 1; }
$PY scripts/africloud-pair-peer.py --selftest || { echo "PC AFRICLOUD PAIR TEST FAILED (peer selftest)"; exit 1; }

W="$(mktemp -d "$T/pc-africloud-pair.XXXXXX")"
if ! bash scripts/build-afrihost.sh "$W/bins"; then
    rm -rf "$W"
    echo "PC AFRICLOUD PAIR TEST FAILED (build-afrihost)"
    exit 1
fi
if ! cmp -s "$W/bins/afri-pair-x86_64.bin" "kernel/src/pc/afri-pair-x86_64.bin"; then
    echo "  FAIL: kernel/src/pc/afri-pair-x86_64.bin differs from freshly built $W/bins/afri-pair-x86_64.bin"
    rm -rf "$W"
    echo "PC AFRICLOUD PAIR TEST FAILED (bin reproducibility)"
    exit 1
fi
BIN_BYTES="$(wc -c < kernel/src/pc/afri-pair-x86_64.bin | tr -d ' ')"
if [ "$BIN_BYTES" -gt 262144 ]; then
    echo "  FAIL: afri-pair-x86_64.bin is $BIN_BYTES B (> 262144 B)"
    rm -rf "$W"
    echo "PC AFRICLOUD PAIR TEST FAILED (size limit)"
    exit 1
fi
echo "  binary size: ${BIN_BYTES} B (<= 262144 B)"

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target/africloud-pair}"
BL="$(mktemp)"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
export PC_EFI="${PC_EFI:-$CARGO_TARGET_DIR/x86_64-unknown-uefi/debug/mansa-pc.efi}"
if [ ! -r "$PC_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    rm -f "$BL"
    rm -rf "$W"
    echo "PC AFRICLOUD PAIR TEST FAILED (build mansa-pc)"
    exit 1
fi
rm -f "$BL"

export PC_CPU="${PC_CPU:-max}"
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"

clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//'; }

format_nvme() {
    local img="$1" sp="$2" qp="$3" tag="$4"
    head -c 16777216 /dev/zero > "$img"
    local nv="-drive file=$img,if=none,format=raw,id=d0 -device nvme,serial=$tag,drive=d0"
    qemu-system-aarch64 -M virt -m 256M -display none $nv \
        -serial "tcp:127.0.0.1:$sp,server,nowait" -qmp "tcp:127.0.0.1:$qp,server,nowait" &
    local q=$!
    timeout 120 $PY -u scripts/lib/cell-keys.py "$sp" "$qp" "$W" "claimdisk nvme" "vfsformat v1" > "$W/$tag-fa.log" 2>&1
    kill "$q" 2> /dev/null; wait "$q" 2> /dev/null
    local code
    code="$(clean "$W/$tag-fa.log" | sed -n 's/^vfsformat: to go ahead, type: vfsformat v1 yes \([0-9]*\)$/\1/p' | head -1)"
    [ -n "$code" ] || { echo "vfsformat code missing ($tag)"; return 1; }
    qemu-system-aarch64 -M virt -m 256M -display none $nv \
        -serial "tcp:127.0.0.1:$sp,server,nowait" -qmp "tcp:127.0.0.1:$qp,server,nowait" &
    q=$!
    timeout 120 $PY -u scripts/lib/cell-keys.py "$sp" "$qp" "$W" "vfsformat v1 yes $code" "sync" > "$W/$tag-fb.log" 2>&1
    kill "$q" 2> /dev/null; wait "$q" 2> /dev/null
}

echo "  --- boot 0: format 16 MiB NVMe disks (v1()) ---"
format_nvme "$W/nvme-a.img" 6510 6511 "pair-a" || { rm -rf "$W"; echo "PC AFRICLOUD PAIR TEST FAILED (fmt a)"; exit 1; }
format_nvme "$W/nvme-b.img" 6512 6513 "pair-b" || { rm -rf "$W"; echo "PC AFRICLOUD PAIR TEST FAILED (fmt b)"; exit 1; }
cp "$W/nvme-a.img" "$W/nvme-a2.img"

fail=0
_f() { echo "  FAIL: $1"; fail=1; }

# ---- Leg 1: wire-controls (Boot 1 + Boot 2 persistence) ----
echo "  --- leg 1: Boot 1 (selftest, beacon, MITM, backoff/lockout, pairing, Noise KK) + Boot 2 (cold reboot) ---"
WC_WAN="$W/wc.wan.port"; WC_LAN="$W/wc.lan.port"; WC_CODE="$W/wc.code"; WC_PHASE="$W/wc.phase"
WC_DONE="$W/wc.done"; WC_FAIL="$W/wc.fail"
$PY -u scripts/africloud-pair-peer.py --mode wire-controls "$WC_WAN" "$WC_LAN" "$WC_CODE" "$WC_PHASE" "$WC_DONE" "$WC_FAIL" > "$W/wc.peer.log" 2>&1 &
WC_PEER=$!
for _ in $(seq 1 40); do [ -s "$WC_WAN" ] && [ -s "$WC_LAN" ] && break; sleep 0.1; done
WPORT_WAN="$(cat "$WC_WAN" 2>/dev/null)"
WPORT_LAN="$(cat "$WC_LAN" 2>/dev/null)"
[ -n "$WPORT_WAN" ] && [ -n "$WPORT_LAN" ] || { kill "$WC_PEER" 2>/dev/null; rm -rf "$W"; echo "PC AFRICLOUD PAIR TEST FAILED (wc ports)"; exit 1; }

qemu-system-aarch64 -M virt -m 256M -display none \
    -fw_cfg name=opt/afrisovera/test-grants,string=1 \
    -drive file="$W/nvme-a.img",if=none,format=raw,id=d0 -device nvme,serial=paira1,drive=d0 \
    -netdev "socket,id=n0,connect=127.0.0.1:$WPORT_WAN" -device virtio-net-device,netdev=n0,mac=52:54:00:11:00:01 \
    -netdev "socket,id=n1,connect=127.0.0.1:$WPORT_LAN" -device virtio-net-device,netdev=n1,mac=52:54:00:11:00:02 \
    -serial tcp:127.0.0.1:6514,server,nowait -qmp tcp:127.0.0.1:6515,server,nowait &
Q1=$!

timeout 210 $PY - "$WC_CODE" "$WC_PHASE" "$WC_FAIL" > "$W/wc.boot1.log" 2>&1 << 'PYWC1'
import importlib.util, os, re, socket, sys, time
codefile, phasefile, failfile = sys.argv[1:4]
spec = importlib.util.spec_from_file_location("shell_demo", os.path.join("scripts", "shell-demo.py"))
sd = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sd)

def drain_to(sock, buf, target, timeout=60):
    dl = time.time() + timeout
    while True:
        idx = buf.find(target)
        if idx >= 0:
            end = idx + len(target)
            out = bytes(buf[:end])
            del buf[:end]
            return out
        left = dl - time.time()
        if left <= 0:
            raise TimeoutError(f"timeout {target!r}; tail={bytes(buf[-200:])!r}")
        sock.settimeout(left)
        ch = sock.recv(4096)
        if not ch:
            raise EOFError("serial EOF")
        buf.extend(ch)

def wait_marker(path, timeout=90):
    dl = time.time() + timeout
    while time.time() < dl:
        if os.path.exists(failfile):
            raise RuntimeError(f"peer failed: {open(failfile).read()}")
        if os.path.exists(path):
            return
        time.sleep(0.05)
    raise TimeoutError(f"timed out waiting for {path}")

s = sd.connect_serial(6514, ceiling=120)
buf = bytearray()
drain_to(s, buf, sd.PROMPT, 120); buf.clear()

for cmd in [
    "afrinet zone eth1 lan",
    "afrinet ip eth1 192.168.10.1 255.255.255.0",
    "afriwall enable",
    "africloud selftest",
]:
    s.sendall(cmd.encode() + b"\n")
    out = drain_to(s, buf, sd.PROMPT, 60)
    print(out.decode(errors="replace"), end="", flush=True)

# Avoid :58..:59 UTC epoch boundary rollover during handshake
if int(time.time()) % 60 >= 57:
    time.sleep(3.5)

s.sendall(b"africloud pair\n")
out_c1 = drain_to(s, buf, b"udp:51821)\r\n", 45)
txt1 = out_c1.decode(errors="replace")
print(txt1, end="", flush=True)
m1 = re.search(r"PAIR_CODE=([0-9A-Z]{4}-[0-9A-Z]{4})", txt1)
assert m1, f"missing PAIR_CODE in {txt1!r}"
open(codefile, "w").write(m1.group(1) + "\n")

dl = time.time() + 60
while time.time() < dl:
    if os.path.exists(failfile) or os.path.exists(phasefile + ".p2"):
        break
    s.settimeout(0.1)
    try:
        ch = s.recv(4096)
        if ch:
            print(ch.decode(errors="replace"), end="", flush=True)
    except socket.timeout:
        pass
wait_marker(phasefile + ".p2", timeout=30)

s.sendall(b"\x03")
tail1 = drain_to(s, buf, sd.PROMPT, 30)
print(tail1.decode(errors="replace"), end="", flush=True)

if int(time.time()) % 60 >= 57:
    time.sleep(3.5)

s.sendall(b"africloud pair\n")
out_c2 = drain_to(s, buf, b"udp:51821)\r\n", 45)
txt2 = out_c2.decode(errors="replace")
print(txt2, end="", flush=True)
m2 = re.search(r"PAIR_CODE=([0-9A-Z]{4}-[0-9A-Z]{4})", txt2)
assert m2, f"missing PAIR_CODE 2 in {txt2!r}"
open(codefile + ".2", "w").write(m2.group(1) + "\n")

dl = time.time() + 60
while time.time() < dl:
    if os.path.exists(failfile) or os.path.exists(phasefile + ".p3"):
        break
    s.settimeout(0.1)
    try:
        ch = s.recv(4096)
        if ch:
            print(ch.decode(errors="replace"), end="", flush=True)
    except socket.timeout:
        pass
wait_marker(phasefile + ".p3", timeout=30)

s.sendall(b"\x03")
tail2 = drain_to(s, buf, sd.PROMPT, 30)
print(tail2.decode(errors="replace"), end="", flush=True)

for cmd in ["afriwall status", "africloud status", "sync"]:
    s.sendall(cmd.encode() + b"\n")
    out = drain_to(s, buf, sd.PROMPT, 30)
    print(out.decode(errors="replace"), end="", flush=True)
s.close()
PYWC1
kill "$Q1" 2>/dev/null; wait "$Q1" 2>/dev/null

# Boot 2: Cold reboot on same nvme-a.img
qemu-system-aarch64 -M virt -m 256M -display none \
    -fw_cfg name=opt/afrisovera/test-grants,string=1 \
    -drive file="$W/nvme-a.img",if=none,format=raw,id=d0 -device nvme,serial=paira2,drive=d0 \
    -netdev "socket,id=n0,connect=127.0.0.1:$WPORT_WAN" -device virtio-net-device,netdev=n0,mac=52:54:00:11:00:01 \
    -netdev "socket,id=n1,connect=127.0.0.1:$WPORT_LAN" -device virtio-net-device,netdev=n1,mac=52:54:00:11:00:02 \
    -serial tcp:127.0.0.1:6516,server,nowait -qmp tcp:127.0.0.1:6517,server,nowait &
Q2=$!

timeout 150 $PY - "$WC_PHASE" "$WC_DONE" "$WC_FAIL" > "$W/wc.boot2.log" 2>&1 << 'PYWC2'
import importlib.util, os, socket, sys, time
phasefile, donefile, failfile = sys.argv[1:4]
spec = importlib.util.spec_from_file_location("shell_demo", os.path.join("scripts", "shell-demo.py"))
sd = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sd)

def drain_to(sock, buf, target, timeout=60):
    dl = time.time() + timeout
    while True:
        idx = buf.find(target)
        if idx >= 0:
            end = idx + len(target)
            out = bytes(buf[:end])
            del buf[:end]
            return out
        left = dl - time.time()
        if left <= 0:
            raise TimeoutError(f"timeout {target!r}; tail={bytes(buf[-200:])!r}")
        sock.settimeout(left)
        ch = sock.recv(4096)
        if not ch:
            raise EOFError("serial EOF")
        buf.extend(ch)

s = sd.connect_serial(6516, ceiling=120)
buf = bytearray()
drain_to(s, buf, sd.PROMPT, 120); buf.clear()

for cmd in [
    "afrinet zone eth1 lan",
    "afrinet ip eth1 192.168.10.1 255.255.255.0",
    "afriwall enable",
    "africloud status",
]:
    s.sendall(cmd.encode() + b"\n")
    out = drain_to(s, buf, sd.PROMPT, 60)
    print(out.decode(errors="replace"), end="", flush=True)

s.sendall(b"africloud serve\n")
print(drain_to(s, buf, b"peers=1)\r\n", 45).decode(errors="replace"), end="", flush=True)
open(phasefile + ".b2go", "w").write("go\n")

dl = time.time() + 60
while time.time() < dl:
    if os.path.exists(donefile) or os.path.exists(failfile):
        break
    s.settimeout(0.1)
    try:
        ch = s.recv(4096)
        if ch:
            print(ch.decode(errors="replace"), end="", flush=True)
    except socket.timeout:
        pass
time.sleep(0.2)

s.sendall(b"\x03")
tail = drain_to(s, buf, sd.PROMPT, 30)
print(tail.decode(errors="replace"), end="", flush=True)
s.sendall(b"sync\n")
drain_to(s, buf, sd.PROMPT, 30)
s.close()
PYWC2
kill "$Q2" 2>/dev/null; wait "$Q2" 2>/dev/null
wait "$WC_PEER" 2>/dev/null
WC_PRC=$?
echo "  --- wire-controls peer (rc=$WC_PRC) ---"
sed 's/^/  | /' "$W/wc.peer.log"

S1="$(clean "$W/wc.boot1.log")"
S2="$(clean "$W/wc.boot2.log")"
[ "$WC_PRC" -eq 0 ] && [ -f "$WC_DONE" ] && [ ! -f "$WC_FAIL" ] || _f "wire-controls peer failed (rc=$WC_PRC)"
grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$S1" && _f "boot 1 kernel panic"
grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$S2" && _f "boot 2 kernel panic"
grep -aq '\[africloud\] kernel selftest: afriwall_51821=true node_sk_rename_rofs=true report_mask=true' <<< "$S1" || _f "boot 1 kernel selftest failed"
grep -aq '\[afri-pair\] selftest PASSED' <<< "$S1" || _f "boot 1 ring-3 selftest failed"
grep -aq '\[afri-pair\] PAIR_COMMIT rejected (fails=1/3 backoff=5s)' <<< "$S1" || _f "Control (i) MITM PAIR_COMMIT reject missing"
grep -aq '\[afri-pair\] refused Noise XX before m2: 5s backoff active' <<< "$S1" || _f "Control (i) 5s backoff refusal missing"
grep -aq '\[afri-pair\] PAIR_COMMIT rejected (fails=3/3 locked out 300s, code rotated)' <<< "$S1" || _f "Control (ii) 3-try lockout log missing"
grep -aq '\[afri-pair\] refused Noise XX before m2: locked out 300s' <<< "$S1" || _f "Control (ii) locked out refusal missing"
grep -aq '\[afri-pair\] paired peer ok (Noise XX -> Noise KK pinned, join_mode=off)' <<< "$S1" || _f "boot 1 clean pairing log missing"
grep -aq '\[afri-pair\] refused Noise XX before m2: join_mode off' <<< "$S1" || _f "Control (iv) join_mode=off Noise XX refusal missing"
grep -aq '\[afri-pair\] refused unpaired Noise KK peer before m2' <<< "$S1" || _f "Control (iv) unpaired Noise KK refusal missing"
grep -aq '\[afri-pair\] Noise KK authenticated peer ok' <<< "$S1" || _f "boot 1 Noise KK auth missing"
grep -aqE '^\[afriwall\] drops: .* deny=[1-9][0-9]* .* egress=[2-9][0-9]* ' <<< "$S1" || _f "boot 1 AfriWall WAN/VLAN :51821 drops not counted"
grep -aqE '^\[africloud\] 1 ended; sockets open 0/0/0; s3_open 0; frames ([0-9]+)->\1 \(ok\)$' <<< "$S1" || _f "boot 1 socket/frame leak"
grep -aq '\[africloud\] status: peers=1 ' <<< "$S1" || _f "boot 1 status peers=1 missing"
grep -aq '\[africloud\] status: peers=1 ' <<< "$S2" || _f "boot 2 cold-reboot status peers=1 missing"
grep -aq '\[afri-pair\] Noise KK server listening tcp:4400 udp:51821 (join_mode=off, peers=1)' <<< "$S2" || _f "boot 2 serve log missing"
grep -aq '\[afri-pair\] Noise KK authenticated peer ok' <<< "$S2" || _f "boot 2 Noise KK persistence failed"
grep -aq '\[afri-pair\] refused Noise XX before m2: join_mode off' <<< "$S2" || _f "boot 2 Noise XX refusal missing"
grep -aq '\[afri-pair\] refused unpaired Noise KK peer before m2' <<< "$S2" || _f "boot 2 stranger KK refusal missing"
grep -aqE '^\[africloud\] 1 ended; sockets open 0/0/0; s3_open 0; frames ([0-9]+)->\1 \(ok\)$' <<< "$S2" || _f "boot 2 socket/frame leak"
GAP1="$(grep -aoE '^\[africloud\] max tick gap: [0-9]+ us$' <<< "$S1" | grep -oE '[0-9]+' | head -1)"
GAP2="$(grep -aoE '^\[africloud\] max tick gap: [0-9]+ us$' <<< "$S2" | grep -oE '[0-9]+' | head -1)"
[ -n "$GAP1" ] && [ "$GAP1" -le 50000 ] || _f "boot 1 tick gap ${GAP1:-missing} > 50000 us"
[ -n "$GAP2" ] && [ "$GAP2" -le 50000 ] || _f "boot 2 tick gap ${GAP2:-missing} > 50000 us"

# ---- Leg 2: 2-QEMU VM-A <-> VM-B pairing + Control (iii) stale & replayed beacons ----
echo "  --- leg 2: 2-QEMU VM-A (pair) <-> VM-B (join) + Control (iii) stale/replayed beacons ---"
D_WA="$W/d.wa.port"; D_WB="$W/d.wb.port"; D_LA="$W/d.la.port"; D_LB="$W/d.lb.port"
D_CODE="$W/d.code"; D_READY="$W/d.ready"; D_STOP="$W/d.stop"
$PY -u scripts/africloud-pair-peer.py --mode dual-vm "$D_WA" "$D_WB" "$D_LA" "$D_LB" "$D_CODE" "$D_READY" "$D_STOP" > "$W/dual.peer.log" 2>&1 &
DUAL_PEER=$!
for _ in $(seq 1 40); do [ -s "$D_WA" ] && [ -s "$D_WB" ] && [ -s "$D_LA" ] && [ -s "$D_LB" ] && break; sleep 0.1; done
P_WA="$(cat "$D_WA" 2>/dev/null)"; P_WB="$(cat "$D_WB" 2>/dev/null)"
P_LA="$(cat "$D_LA" 2>/dev/null)"; P_LB="$(cat "$D_LB" 2>/dev/null)"
[ -n "$P_WA" ] && [ -n "$P_WB" ] && [ -n "$P_LA" ] && [ -n "$P_LB" ] || { kill "$DUAL_PEER" 2>/dev/null; _f "dual-vm ports failed"; }

qemu-system-aarch64 -M virt -m 256M -display none \
    -fw_cfg name=opt/afrisovera/test-grants,string=1 \
    -drive file="$W/nvme-a2.img",if=none,format=raw,id=d0 -device nvme,serial=duala,drive=d0 \
    -netdev "socket,id=n0,connect=127.0.0.1:$P_WA" -device virtio-net-device,netdev=n0,mac=52:54:00:33:00:01 \
    -netdev "socket,id=n1,connect=127.0.0.1:$P_LA" -device virtio-net-device,netdev=n1,mac=52:54:00:33:00:02 \
    -serial tcp:127.0.0.1:6518,server,nowait -qmp tcp:127.0.0.1:6519,server,nowait &
QA=$!
qemu-system-aarch64 -M virt -m 256M -display none \
    -fw_cfg name=opt/afrisovera/test-grants,string=1 \
    -drive file="$W/nvme-b.img",if=none,format=raw,id=d0 -device nvme,serial=dualb,drive=d0 \
    -netdev "socket,id=n0,connect=127.0.0.1:$P_WB" -device virtio-net-device,netdev=n0,mac=52:54:00:44:00:01 \
    -netdev "socket,id=n1,connect=127.0.0.1:$P_LB" -device virtio-net-device,netdev=n1,mac=52:54:00:44:00:02 \
    -serial tcp:127.0.0.1:6520,server,nowait -qmp tcp:127.0.0.1:6521,server,nowait &
QB=$!

timeout 180 $PY - "$D_CODE" "$D_READY" "$D_STOP" "$W/dual.a.log" "$W/dual.b.log" << 'PYDUAL'
import importlib.util, os, re, socket, sys, time
codefile, readyfile, stopfile, loga, logb = sys.argv[1:6]
spec = importlib.util.spec_from_file_location("shell_demo", os.path.join("scripts", "shell-demo.py"))
sd = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sd)

def drain_to(sock, buf, target, timeout=90):
    dl = time.time() + timeout
    while True:
        idx = buf.find(target)
        if idx >= 0:
            end = idx + len(target)
            out = bytes(buf[:end])
            del buf[:end]
            return out
        left = dl - time.time()
        if left <= 0:
            raise TimeoutError(f"timeout {target!r}; tail={bytes(buf[-200:])!r}")
        sock.settimeout(left)
        ch = sock.recv(4096)
        if not ch:
            raise EOFError("serial EOF")
        buf.extend(ch)

sa = sd.connect_serial(6518, ceiling=120)
sb = sd.connect_serial(6520, ceiling=120)
ba, bb = bytearray(), bytearray()
drain_to(sa, ba, sd.PROMPT, 120); ba.clear()
drain_to(sb, bb, sd.PROMPT, 120); bb.clear()

acca, accb = bytearray(), bytearray()
for cmd in ["afrinet zone eth1 lan", "afrinet ip eth1 192.168.10.1 255.255.255.0", "afriwall enable"]:
    sa.sendall(cmd.encode() + b"\n")
    acca.extend(drain_to(sa, ba, sd.PROMPT, 60))
for cmd in ["afrinet zone eth1 lan", "afrinet ip eth1 192.168.10.2 255.255.255.0", "afriwall enable"]:
    sb.sendall(cmd.encode() + b"\n")
    accb.extend(drain_to(sb, bb, sd.PROMPT, 60))

if int(time.time()) % 60 >= 57:
    time.sleep(3.5)

sa.sendall(b"africloud pair\n")
pa = drain_to(sa, ba, b"udp:51821)\r\n", 45)
acca.extend(pa)
m = re.search(r"PAIR_CODE=([0-9A-Z]{4}-[0-9A-Z]{4})", pa.decode(errors="replace"))
assert m, f"missing PAIR_CODE on VM-A: {pa!r}"
code_str = m.group(1)
open(codefile, "w").write(code_str + "\n")

# Test case-insensitive normalization without hyphen; signal peer once VM-B is listening on udp:51821
lower_code = code_str.replace("-", "").lower()
sb.sendall(f"africloud join {lower_code}\n".encode())
accb.extend(drain_to(sb, bb, b"listening udp:51821", 30))
open(readyfile, "w").write("go\n")
accb.extend(drain_to(sb, bb, sd.PROMPT, 60))

for cmd in ["africloud peers", "sync"]:
    sb.sendall(cmd.encode() + b"\n")
    accb.extend(drain_to(sb, bb, sd.PROMPT, 30))

dl = time.time() + 10
while time.time() < dl:
    sa.settimeout(0.1)
    try:
        ch = sa.recv(4096)
        if ch:
            acca.extend(ch)
            if b"paired peer ok" in acca:
                break
    except socket.timeout:
        pass

sa.sendall(b"\x03")
acca.extend(drain_to(sa, ba, sd.PROMPT, 30))
for cmd in ["africloud peers", "sync"]:
    sa.sendall(cmd.encode() + b"\n")
    acca.extend(drain_to(sa, ba, sd.PROMPT, 30))

open(stopfile, "w").write("stop\n")
open(loga, "wb").write(bytes(acca))
open(logb, "wb").write(bytes(accb))
sa.close(); sb.close()
PYDUAL
kill "$QA" 2>/dev/null; wait "$QA" 2>/dev/null
kill "$QB" 2>/dev/null; wait "$QB" 2>/dev/null
kill "$DUAL_PEER" 2>/dev/null; wait "$DUAL_PEER" 2>/dev/null
echo "  --- dual-vm peer ---"
sed 's/^/  | /' "$W/dual.peer.log"

SA="$(clean "$W/dual.a.log")"
SB="$(clean "$W/dual.b.log")"
grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$SA" && _f "dual-vm VM-A panic"
grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$SB" && _f "dual-vm VM-B panic"
grep -aq '\[afri-pair\] dropped invalid/stale beacon' <<< "$SB" || _f "Control (iii) stale beacon drop missing on VM-B"
grep -aq '\[afri-pair\] dropped replayed beacon' <<< "$SB" || _f "Control (iii) replayed beacon drop missing on VM-B"
grep -aq '\[afri-pair\] beacon verified peer=192\.168\.10\.1:4400' <<< "$SB" || _f "dual-vm VM-B beacon verify missing"
grep -aq '\[afri-pair\] joined cluster ok (pinned Noise KK)' <<< "$SB" || _f "dual-vm VM-B join failed"
grep -aq '\[afri-pair\] paired peer ok (Noise XX -> Noise KK pinned, join_mode=off)' <<< "$SA" || _f "dual-vm VM-A pair failed"
grep -aq '\[africloud\] paired_peers=1' <<< "$SA" || _f "dual-vm VM-A paired_peers=1 missing"
grep -aq '\[africloud\] paired_peers=1' <<< "$SB" || _f "dual-vm VM-B paired_peers=1 missing"
grep -aqE '^\[africloud\] 1 ended; sockets open 0/0/0; s3_open 0; frames ([0-9]+)->\1 \(ok\)$' <<< "$SA" || _f "dual-vm VM-A leak"
grep -aqE '^\[africloud\] 1 ended; sockets open 0/0/0; s3_open 0; frames ([0-9]+)->\1 \(ok\)$' <<< "$SB" || _f "dual-vm VM-B leak"

# ---- Boot 3: No test-grants fail-closed check ----
echo "  --- boot 3: no test-grants refuses selftest and seed ---"
qemu-system-aarch64 -M virt -m 256M -display none \
    -serial tcp:127.0.0.1:6522,server,nowait -qmp tcp:127.0.0.1:6523,server,nowait &
Q3=$!
timeout 90 $PY -u scripts/lib/cell-keys.py 6522 6523 "$W" "africloud selftest" "africloud seed" > "$W/boot3.log" 2>&1
kill "$Q3" 2>/dev/null; wait "$Q3" 2>/dev/null
S3="$(clean "$W/boot3.log")"
grep -aq '\[africloud\] selftest refused: requires fw_cfg opt/afrisovera/test-grants' <<< "$S3" || _f "boot 3 selftest was not refused without test-grants"
grep -aq '\[africloud\] seed refused: requires fw_cfg opt/afrisovera/test-grants' <<< "$S3" || _f "boot 3 seed was not refused without test-grants"

rm -f "$W"/*.img
if [ "$fail" -eq 0 ]; then
    rm -rf "$W"
    echo "PC AFRICLOUD PAIR TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC AFRICLOUD PAIR TEST FAILED"
exit 1
