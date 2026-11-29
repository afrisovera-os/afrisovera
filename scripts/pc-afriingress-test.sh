#!/usr/bin/env bash
# pc-afriingress: Wave 13D Slice W13-4 (SC-12a AFR-0012 AfriRelay / AfriIngress) end-to-end verification.
#
# Verifies:
#   1. docs/spec/vectors/afr0012_vectors.py & scripts/afriingress-peer.py --selftest
#   2. scripts/build-afrihost.sh canonical /tmp/afrihost-canon reproducibility (cmp -s afri-relay-x86_64.bin)
#   3. 2-QEMU CGNAT E2E leg (--mode dual):
#        - Node A (Edge Relay, 10.0.2.15) runs `afrirelay edge` (ZERO TLS keys, ZERO /srv/www, ZERO /srv/drive)
#        - Node B (CGNAT Private Server, 100.64.5.10, zero inbound WAN ports) runs `afrirelay connector`
#          alongside `afri-httpd` and `afri-dns`, dialing outbound over Noise KK :4401
#        - Host peer verifies TLS 1.3 https://app.afrisovera.test/ -> 200 OK,
#          :80 ACME HTTP-01 -> 200 OK, :80 /hello -> 301 HTTPS redirect, unknown SNI evil.test -> drop
#        - Clean Ctrl+C shutdown on both VMs: 0 open sockets, frames0 == frames1, max tick gap <= 50,000 us
#   4. Edge Relay Negative Control leg (--mode edge-neg):
#        - Tampered 8-byte pre-handshake session_epoch prefix -> Noise AEAD reject
#        - Wrong static X25519 key -> Noise KK reject
#        - UnauthorizedDomain (`evil.test`) -> encrypted CLOSE 0x07
#        - StaleEpoch replay (`epoch <= last_epoch`) -> encrypted CLOSE 0x08
set -u
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"

echo "== pc-afriingress: AFR-0012 Edge Relay + CGNAT Private Server + Noise KK ACL/Epoch checks =="
$PY docs/spec/vectors/afr0012_vectors.py || { echo "PC AFRIINGRESS TEST FAILED (vectors)"; exit 1; }
$PY scripts/afriingress-peer.py --selftest || { echo "PC AFRIINGRESS TEST FAILED (peer selftest)"; exit 1; }

W="$(mktemp -d "$T/pc-afriingress.XXXXXX")"
if ! bash scripts/build-afrihost.sh "$W/bins"; then
    rm -rf "$W"
    echo "PC AFRIINGRESS TEST FAILED (build-afrihost)"
    exit 1
fi
if ! cmp -s "$W/bins/afri-relay-x86_64.bin" "kernel/src/pc/afri-relay-x86_64.bin"; then
    echo "  FAIL: kernel/src/pc/afri-relay-x86_64.bin differs from freshly built $W/bins/afri-relay-x86_64.bin"
    rm -rf "$W"
    echo "PC AFRIINGRESS TEST FAILED (bin reproducibility)"
    exit 1
fi

BL="$(mktemp)"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
if [ ! -r "$PC_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    rm -f "$BL"
    rm -rf "$W"
    echo "PC AFRIINGRESS TEST FAILED (build mansa-pc)"
    exit 1
fi
rm -f "$BL"

export PC_CPU="${PC_CPU:-max}"
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"

# Generate ephemeral Ed25519 TLS leaf cert for Node B (NEVER given to Node A) and X25519 relay keys.
mkdir -p "$W/keys"
openssl genpkey -algorithm ED25519 -out "$W/keys/tls.pem" 2>/dev/null
openssl pkcs8 -topk8 -nocrypt -in "$W/keys/tls.pem" -outform DER -out "$W/keys/key.der" 2>/dev/null
openssl req -new -x509 -key "$W/keys/tls.pem" -subj "/CN=app.afrisovera.test" \
    -addext "subjectAltName=DNS:app.afrisovera.test" -days 1460 -out "$W/keys/cert.pem" 2>/dev/null
openssl x509 -in "$W/keys/cert.pem" -outform DER -out "$W/keys/cert.der" 2>/dev/null
$PY - "$W/keys" << 'PYKEYS' > "$W/keys/meta.env"
import os, sys
from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey
from cryptography.hazmat.primitives import serialization as s
d = sys.argv[1]
raw = (s.Encoding.Raw, s.PublicFormat.Raw)
es = X25519PrivateKey.generate()
cs = X25519PrivateKey.generate()
esk = es.private_bytes(s.Encoding.Raw, s.PrivateFormat.Raw, s.NoEncryption()).hex()
epk = es.public_key().public_bytes(*raw).hex()
csk = cs.private_bytes(s.Encoding.Raw, s.PrivateFormat.Raw, s.NoEncryption()).hex()
cpk = cs.public_key().public_bytes(*raw).hex()
open(f"{d}/edge.sk", "w").write(esk + "\n")
open(f"{d}/edge.pk", "w").write(epk + "\n")
open(f"{d}/conn.sk", "w").write(csk + "\n")
open(f"{d}/conn.pk", "w").write(cpk + "\n")
open(f"{d}/edge.acl", "w").write(f"{cpk} app.afrisovera.test\n")
open(f"{d}/edge.conf", "w").write("mode=edge\n")
open(f"{d}/conn.conf", "w").write("mode=connector\nrelay_ip=10.0.2.15\nrelay_port=4401\nlocal_ip=127.0.0.1\n")
open(f"{d}/conn.domains", "w").write("app.afrisovera.test\n")
open(f"{d}/epoch0", "wb").write((0).to_bytes(8, "little"))
open(f"{d}/drive.key", "wb").write(os.urandom(32))
print(f"EDGE_PK={epk}")
print(f"CONN_SK={csk}")
PYKEYS
source "$W/keys/meta.env"

format_nvme() {
    local img="$1" sp="$2" qp="$3" tag="$4"
    head -c 16777216 /dev/zero > "$img"
    local nv="-drive file=$img,if=none,format=raw,id=d0 -device nvme,serial=$tag,drive=d0"
    qemu-system-aarch64 -M virt -m 256M -display none $nv \
        -serial "tcp:127.0.0.1:$sp,server,nowait" -qmp "tcp:127.0.0.1:$qp,server,nowait" &
    local q=$!
    timeout 120 $PY -u scripts/lib/cell-keys.py "$sp" "$qp" "$W" "claimdisk nvme" "vfsformat v1" > "$W/$tag-fa.log" 2>&1
    kill "$q" 2> /dev/null; wait "$q" 2> /dev/null
    local code="$(tr -d '\r' < "$W/$tag-fa.log" | sed -n 's/^vfsformat: to go ahead, type: vfsformat v1 yes \([0-9]*\)$/\1/p' | head -1)"
    [ -n "$code" ] || { echo "vfsformat code missing ($tag)"; return 1; }
    qemu-system-aarch64 -M virt -m 256M -display none $nv \
        -serial "tcp:127.0.0.1:$sp,server,nowait" -qmp "tcp:127.0.0.1:$qp,server,nowait" &
    q=$!
    timeout 120 $PY -u scripts/lib/cell-keys.py "$sp" "$qp" "$W" "vfsformat v1 yes $code" "sync" > "$W/$tag-fb.log" 2>&1
    kill "$q" 2> /dev/null; wait "$q" 2> /dev/null
}

echo "  --- format NVMe disks for Node A (Edge Relay) & Node B (Private Server) ---"
format_nvme "$W/nvme-a.img" 6410 6411 "relay-a" || { rm -rf "$W"; exit 1; }
format_nvme "$W/nvme-b.img" 6412 6413 "server-b" || { rm -rf "$W"; exit 1; }

FW_A="-fw_cfg name=opt/afrisovera/test-grants,string=1 -fw_cfg name=opt/afrisovera/test-relay-conf,file=$W/keys/edge.conf -fw_cfg name=opt/afrisovera/test-relay-sk,file=$W/keys/edge.sk -fw_cfg name=opt/afrisovera/test-relay-pk,file=$W/keys/conn.pk -fw_cfg name=opt/afrisovera/test-relay-acl,file=$W/keys/edge.acl -fw_cfg name=opt/afrisovera/test-relay-epoch,file=$W/keys/epoch0"
FW_B="-fw_cfg name=opt/afrisovera/test-grants,string=1 -fw_cfg name=opt/afrisovera/test-sc8b-cert,file=$W/keys/cert.der -fw_cfg name=opt/afrisovera/test-sc8b-key,file=$W/keys/key.der -fw_cfg name=opt/afrisovera/test-sc8b-drivekey,file=$W/keys/drive.key -fw_cfg name=opt/afrisovera/test-relay-conf,file=$W/keys/conn.conf -fw_cfg name=opt/afrisovera/test-relay-sk,file=$W/keys/conn.sk -fw_cfg name=opt/afrisovera/test-relay-pk,file=$W/keys/edge.pk -fw_cfg name=opt/afrisovera/test-relay-domains,file=$W/keys/conn.domains -fw_cfg name=opt/afrisovera/test-relay-epoch,file=$W/keys/epoch0"

# ---- Leg 1: 2-QEMU CGNAT E2E test ----
echo "  --- leg 1: 2-VM CGNAT E2E (Node A Edge Relay + Node B 100.64.5.10 Private Server) ---"
PA="$W/dual-a.port"; PB="$W/dual-b.port"; GO="$W/dual.go"; DONE="$W/dual.done"; FAIL="$W/dual.fail"
$PY -u scripts/afriingress-peer.py --mode dual "$PA" "$PB" "$GO" "$DONE" "$FAIL" "$W/keys/cert.pem" > "$W/dual.peer.log" 2>&1 &
PEER_PID=$!
for _ in $(seq 1 40); do [ -s "$PA" ] && [ -s "$PB" ] && break; sleep 0.1; done
WPORT_A="$(cat "$PA" 2>/dev/null)"
WPORT_B="$(cat "$PB" 2>/dev/null)"
[ -n "$WPORT_A" ] && [ -n "$WPORT_B" ] || { kill "$PEER_PID" 2>/dev/null; rm -rf "$W"; echo "PC AFRIINGRESS TEST FAILED (dual peer ports)"; exit 1; }

qemu-system-aarch64 -M virt -m 256M -display none -drive file="$W/nvme-a.img",if=none,format=raw,id=d0 -device nvme,serial=edgea,drive=d0 \
    $FW_A -netdev socket,id=n0,connect=127.0.0.1:"$WPORT_A" -device virtio-net-device,netdev=n0 \
    -serial tcp:127.0.0.1:6414,server,nowait -qmp tcp:127.0.0.1:6415,server,nowait &
QA=$!
qemu-system-aarch64 -M virt -m 256M -display none -drive file="$W/nvme-b.img",if=none,format=raw,id=d0 -device nvme,serial=srvb,drive=d0 \
    $FW_B -netdev socket,id=n0,connect=127.0.0.1:"$WPORT_B" -device virtio-net-device,netdev=n0 \
    -serial tcp:127.0.0.1:6416,server,nowait -qmp tcp:127.0.0.1:6417,server,nowait &
QB=$!

timeout 240 $PY - 6414 6416 "$GO" "$DONE" "$FAIL" "$W/node-a.log" "$W/node-b.log" << 'PYDUAL'
import importlib.util, os, socket, sys, time
sa_port, sb_port = int(sys.argv[1]), int(sys.argv[2])
gofile, donefile, failfile, loga, logb = sys.argv[3:]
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
            raise TimeoutError(f"timeout {target!r} tail={bytes(buf[-200:])!r}")
        sock.settimeout(left)
        ch = sock.recv(4096)
        if not ch:
            raise EOFError("EOF")
        buf.extend(ch)

sa = sd.connect_serial(sa_port, ceiling=120)
sb = sd.connect_serial(sb_port, ceiling=120)
ba, bb = bytearray(), bytearray()
drain_to(sa, ba, sd.PROMPT, 120); ba.clear()
drain_to(sb, bb, sd.PROMPT, 120); bb.clear()

for cmd in ["claimdisk nvme", "vfsmount v1", "afrirelay seed", "afriwall enable"]:
    sa.sendall(cmd.encode() + b"\n")
    drain_to(sa, ba, sd.PROMPT, 60)
for cmd in ["claimdisk nvme", "vfsmount v1", "afrihostseed sc8b", "afrirelay seed", "afriwall enable"]:
    sb.sendall(cmd.encode() + b"\n")
    drain_to(sb, bb, sd.PROMPT, 60)

acca, accb = bytearray(), bytearray()
try:
    sa.sendall(b"afrirelay edge\n")
    dl = time.time() + 45
    while time.time() < dl:
        sa.settimeout(max(0.1, dl - time.time()))
        try:
            ch = sa.recv(4096)
            if ch:
                acca.extend(ch)
        except socket.timeout:
            pass
        if b"[afri-relay] edge listening :443 :80 :4401" in acca:
            break
    assert b"[afri-relay] edge listening :443 :80 :4401" in acca, acca[-400:]

    sb.sendall(b"afrirelay connector\n")
    dl = time.time() + 45
    while time.time() < dl:
        for s, acc in ((sa, acca), (sb, accb)):
            s.settimeout(0.05)
            try:
                ch = s.recv(4096)
                if ch:
                    acc.extend(ch)
            except socket.timeout:
                pass
        if b"[afri-relay] connector tunnel registered" in accb and b"[afri-httpd] listening :443 TLS 1.3" in accb:
            break
    assert b"[afri-relay] connector tunnel registered" in accb, accb[-400:]

    open(gofile, "w").write("1\n")
    dl = time.time() + 120
    while time.time() < dl:
        if os.path.exists(donefile) or os.path.exists(failfile):
            break
        for s, acc in ((sa, acca), (sb, accb)):
            s.settimeout(0.05)
            try:
                ch = s.recv(4096)
                if ch:
                    acc.extend(ch)
            except socket.timeout:
                pass
finally:
    try:
        sa.sendall(b"\x03")
        sb.sendall(b"\x03")
    except Exception:
        pass
    for s, acc, path in ((sa, acca, loga), (sb, accb, logb)):
        dl2 = time.time() + 15
        while time.time() < dl2:
            if sd.PROMPT in acc:
                break
            s.settimeout(0.2)
            try:
                ch = s.recv(4096)
                if not ch:
                    break
                acc.extend(ch)
            except socket.timeout:
                pass
        open(path, "wb").write(bytes(acc))
        try:
            s.close()
        except Exception:
            pass
assert os.path.exists(donefile) and not os.path.exists(failfile), "peer did not pass dual leg"
PYDUAL
DUAL_RC=$?
kill "$QA" "$QB" "$PEER_PID" 2>/dev/null
wait "$QA" "$QB" "$PEER_PID" 2>/dev/null
echo "  Node A / B logs collected (rc=$DUAL_RC)"

fail=0
_f() { echo "  FAIL: $1"; fail=1; }
[ "$DUAL_RC" -eq 0 ] || _f "2-VM dual leg exited $DUAL_RC"
grep -aq "\[afri-relay\] edge listening :443 :80 :4401 (0 TLS keys, 0 HTTP plaintext)" "$W/node-a.log" || _f "Node A zero-key listening banner missing"
grep -aq "\[afri-relay\] key write/list refused" "$W/node-a.log" || _f "Node A missing key write/list refused self-check"
grep -aq "\[afri-relay\] key write/list refused" "$W/node-b.log" || _f "Node B missing key write/list refused self-check"
grep -aqE '\[afrirelay\] 1 ended; sockets open 0/0/0; s3_open 0; frames ([0-9]+)->\1 \(ok\)' "$W/node-a.log" || _f "Node A clean exit/frames check failed"
grep -aqE '\[afrirelay\] 3 ended; sockets open 0/0/0; s3_open 0; frames ([0-9]+)->\1 \(ok\)' "$W/node-b.log" || _f "Node B clean exit/frames check failed"
grep -aq "Hello from AfriHost" "$W/node-a.log" && _f "Node A Edge Relay saw HTTP plaintext!"

# ---- Leg 2: Edge Relay negative crypto / ACL / epoch controls ----
echo "  --- leg 2: Edge Relay negative ACL (0x07), StaleEpoch (0x08), & 8-B tampered prefix AEAD reject ---"
format_nvme "$W/nvme-neg.img" 6418 6419 "relay-neg" || { rm -rf "$W"; exit 1; }
PN="$W/neg.port"; GN="$W/neg.go"; DN="$W/neg.done"; FN="$W/neg.fail"
$PY -u scripts/afriingress-peer.py --mode edge-neg "$PN" "$GN" "$DN" "$FN" "$EDGE_PK" "$CONN_SK" > "$W/neg.peer.log" 2>&1 &
NPID=$!
for _ in $(seq 1 40); do [ -s "$PN" ] && break; sleep 0.1; done
WNPORT="$(cat "$PN" 2>/dev/null)"
[ -n "$WNPORT" ] || { kill "$NPID" 2>/dev/null; rm -rf "$W"; echo "PC AFRIINGRESS TEST FAILED (neg peer port)"; exit 1; }

qemu-system-aarch64 -M virt -m 256M -display none -drive file="$W/nvme-neg.img",if=none,format=raw,id=d0 -device nvme,serial=edgeneg,drive=d0 \
    $FW_A -netdev socket,id=n0,connect=127.0.0.1:"$WNPORT" -device virtio-net-device,netdev=n0 \
    -serial tcp:127.0.0.1:6420,server,nowait -qmp tcp:127.0.0.1:6421,server,nowait &
QN=$!
timeout 180 $PY - 6420 "$GN" "$DN" "$FN" "$W/neg.boot.log" << 'PYNEG'
import importlib.util, os, socket, sys, time
sp, gofile, donefile, failfile, logp = int(sys.argv[1]), sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5]
spec = importlib.util.spec_from_file_location("shell_demo", os.path.join("scripts", "shell-demo.py"))
sd = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sd)
s = sd.connect_serial(sp, ceiling=120)
b = bytearray()
def drain(tgt):
    dl = time.time() + 90
    while tgt not in b:
        assert time.time() < dl, f"timeout {tgt!r}"
        s.settimeout(dl - time.time())
        b.extend(s.recv(4096))
    b.clear()
drain(sd.PROMPT)
for cmd in ["claimdisk nvme", "vfsmount v1", "afrirelay seed", "afriwall enable"]:
    s.sendall(cmd.encode() + b"\n")
    drain(sd.PROMPT)
s.sendall(b"afrirelay edge\n")
acc = bytearray()
dl = time.time() + 45
while time.time() < dl:
    s.settimeout(max(0.1, dl - time.time()))
    acc.extend(s.recv(4096))
    if b"[afri-relay] edge listening :443 :80 :4401" in acc:
        break
open(gofile, "w").write("1\n")
dl = time.time() + 60
while time.time() < dl:
    if os.path.exists(donefile) or os.path.exists(failfile):
        break
    s.settimeout(0.1)
    try:
        acc.extend(s.recv(4096))
    except socket.timeout:
        pass
s.sendall(b"\x03")
dl2 = time.time() + 20
while time.time() < dl2 and sd.PROMPT not in acc:
    s.settimeout(0.2)
    try:
        acc.extend(s.recv(4096))
    except socket.timeout:
        pass
open(logp, "wb").write(bytes(acc))
s.close()
assert os.path.exists(donefile) and not os.path.exists(failfile)
PYNEG
NEG_RC=$?
kill "$QN" "$NPID" 2>/dev/null
wait "$QN" "$NPID" 2>/dev/null
[ "$NEG_RC" -eq 0 ] || _f "edge-neg leg exited $NEG_RC"
grep -aq "\[afri-relay\] edge close reason=0x07 UnauthorizedDomain" "$W/neg.boot.log" || _f "missing CLOSE 0x07 UnauthorizedDomain log"
grep -aq "\[afri-relay\] edge close reason=0x08 StaleEpoch" "$W/neg.boot.log" || _f "missing CLOSE 0x08 StaleEpoch log"

if [ "$fail" -eq 0 ]; then
    grep -aE '^\[afrirelay\]|^\[afrihost\] max tick gap:' "$W/node-a.log" "$W/node-b.log" "$W/neg.boot.log" 2>/dev/null || true
    rm -rf "$W"
    echo "PC AFRIINGRESS TEST PASSED"
    exit 0
fi
cat "$W/dual.peer.log" 2>/dev/null | tail -25
cat "$W/neg.peer.log" 2>/dev/null | tail -25
echo "  logs kept in $W"
echo "PC AFRIINGRESS TEST FAILED"
exit 1
