#!/usr/bin/env bash
# pc-afrisync: Wave 15B Slice W15-2 (SC-3 AFR-0014 AfriSync Replicated Sovereign Storage) verification.
#
# Verifies:
#   1. docs/spec/vectors/afr0014_vectors.py --selftest & scripts/afrisync-bridge.py --selftest
#   2. scripts/build-afrihost.sh reproducibility (cmp -s kernel/src/pc/afri-sync-x86_64.bin, <= 384 KiB)
#   3. Boot 0: Format two 16 MiB NVMe disks (Node A & Node B) with AFRIVFS3 (v1())
#   4. Boot 1 (2-VM E2E):
#        - ClusterKeys write/list E_PERM + DriveSync .tokens.db refusal + AFSC selftest PASS
#        - Initial Noise_KK :51822 sync of 512 KiB (8-chunk photo.bin) + 4 KiB notes.txt
#        - Mutate 1 chunk (mutate1) -> delta sync (wants=1/8, sent_chunks=1) + SHA-256 parity
#        - Co-hosted `afrisync serve host` (:80, :443, udp:53, :25, :465, :993, :51822 -> 4 ended, 0/0/0 sockets)
#   5. Boot 2 (Crash-Atomic Mid-Transfer Drop + AFSC Seal + Cold Reboot):
#        - Mid-transfer TCP RST drop after ~3 of 8 chunks during mutate2 -> Node B keeps mutate1 SHA-256
#        - Restart/reconnect sweeps .sync_tmp/<hex_id> orphan & completes atomic SYS_VFS_RENAME (93)
#        - seal_at_rest (AFRI_SYNC_CHUNK_V1 ChaCha20-Poly1305) replication -> cold reboot both VMs ->
#          verify persisted sealed files & AEAD+SHA-256 decrypt parity (wants=0/8, 0/0/0 sockets, frames ok)
#   6. Boot 3 (Storage Floor & Trial Mode):
#        - fill75 (>75% used) -> CommitStatus::NoSpace25Pct (status=NoSpace25Pct)
#        - vfs1-trial read-only -> CommitStatus::ReadOnly (status=ReadOnly, 0 writes)
#   7. Boot 4 (Negative Crypto / Traversal / Replay Controls):
#        - Unpaired X25519 peer rejected at Noise KK handshake
#        - MANIFEST_ENTRY traversal/dotfiles (../etc/shadow, .sync_tmp/evil, .tokens.db, dir/.tokens.db) -> Inval
#        - Flipped bit in CHUNK_DATA -> HashMismatch
#        - Replayed sync_epoch <= last_sync_epoch -> StaleEpoch + CLOSE 0x08
set -u
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"

echo "== pc-afrisync: AFR-0014 2-VM Replicated Sovereign Storage + Crash-Atomic AFSC + Controls =="
$PY docs/spec/vectors/afr0014_vectors.py --selftest || { echo "PC AFRISYNC TEST FAILED (vectors)"; exit 1; }
$PY scripts/afrisync-bridge.py --selftest || { echo "PC AFRISYNC TEST FAILED (bridge selftest)"; exit 1; }

W="$(mktemp -d "$T/pc-afrisync.XXXXXX")"
cleanup() {
    local rc=$?
    for p in "${QPID_A:-}" "${QPID_B:-}" "${BR_PID:-}"; do
        [ -n "$p" ] && kill "$p" 2> /dev/null || true
    done
    [ "$rc" -eq 0 ] && rm -rf "$W"
    exit "$rc"
}
trap cleanup EXIT

if ! bash scripts/build-afrihost.sh "$W/bins"; then
    echo "PC AFRISYNC TEST FAILED (build-afrihost)"
    exit 1
fi
if ! cmp -s "$W/bins/afri-sync-x86_64.bin" "kernel/src/pc/afri-sync-x86_64.bin"; then
    echo "  FAIL: kernel/src/pc/afri-sync-x86_64.bin differs from freshly built $W/bins/afri-sync-x86_64.bin"
    echo "PC AFRISYNC TEST FAILED (bin reproducibility)"
    exit 1
fi
BIN_BYTES="$(wc -c < kernel/src/pc/afri-sync-x86_64.bin | tr -d ' ')"
if [ "$BIN_BYTES" -gt $((384 * 1024)) ]; then
    echo "  FAIL: kernel/src/pc/afri-sync-x86_64.bin is $BIN_BYTES bytes (> 384 KiB cap)"
    echo "PC AFRISYNC TEST FAILED (size)"
    exit 1
fi

BL="$(mktemp)"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
if [ ! -r "$PC_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    rm -f "$BL"
    echo "PC AFRISYNC TEST FAILED (build mansa-pc)"
    exit 1
fi
rm -f "$BL"

export PC_CPU="${PC_CPU:-max}"
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"

mkdir -p "$W/keys"
openssl genpkey -algorithm ED25519 -out "$W/keys/tls.pem" 2>/dev/null
openssl pkcs8 -topk8 -nocrypt -in "$W/keys/tls.pem" -outform DER -out "$W/keys/key.der" 2>/dev/null
openssl req -new -x509 -key "$W/keys/tls.pem" -subj "/CN=afrisovera.local" \
    -addext "subjectAltName=DNS:afrisovera.local,IP:10.0.2.15" -days 1460 -out "$W/keys/cert.pem" 2>/dev/null
openssl x509 -in "$W/keys/cert.pem" -outform DER -out "$W/keys/cert.der" 2>/dev/null
openssl genpkey -algorithm ED25519 -out "$W/keys/dkim_key.pem" 2>/dev/null
openssl pkcs8 -topk8 -nocrypt -in "$W/keys/dkim_key.pem" -outform DER -out "$W/keys/dkim_pkcs8.der" 2>/dev/null

$PY - "$W/keys" << 'PYKEYS' > "$W/keys/meta.env"
import os, sys
from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey
from cryptography.hazmat.primitives import serialization as s
d = sys.argv[1]
raw = (s.Encoding.Raw, s.PublicFormat.Raw)
ask = X25519PrivateKey.generate()
bsk = X25519PrivateKey.generate()
a_sk = ask.private_bytes(s.Encoding.Raw, s.PrivateFormat.Raw, s.NoEncryption()).hex()
a_pk = ask.public_key().public_bytes(*raw).hex()
b_sk = bsk.private_bytes(s.Encoding.Raw, s.PrivateFormat.Raw, s.NoEncryption()).hex()
b_pk = bsk.public_key().public_bytes(*raw).hex()
open(f"{d}/a.sk", "w").write(a_sk + "\n")
open(f"{d}/a.pk", "w").write(a_pk + "\n")
open(f"{d}/b.sk", "w").write(b_sk + "\n")
open(f"{d}/b.pk", "w").write(b_pk + "\n")
open(f"{d}/a.peers", "w").write(f"{b_pk} 10.0.2.250:51822\n")
open(f"{d}/b.peers", "w").write(f"{a_pk} 10.0.2.15:51822\n")
open(f"{d}/sync.conf", "w").write("bucket=backup\n")
open(f"{d}/seal.key", "wb").write(os.urandom(32))
open(f"{d}/drive.key", "wb").write(os.urandom(32))
dk = open(f"{d}/dkim_pkcs8.der", "rb").read()
open(f"{d}/dkim.ed25519", "wb").write(dk[-32:])
open(f"{d}/domains.conf", "w").write("local.test\n")
open(f"{d}/users.auth", "wb").write(b"")
print(f"A_SK={a_sk}")
print(f"A_PK={a_pk}")
print(f"B_SK={b_sk}")
print(f"B_PK={b_pk}")
PYKEYS
source "$W/keys/meta.env"

clean() { [ -f "$1" ] && tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//'; }

format_nvme() {
    local img="$1" sp="$2" qp="$3" tag="$4"
    head -c 16777216 /dev/zero > "$img"
    local nv="-drive file=$img,if=none,format=raw,id=d0 -device nvme,serial=$tag,drive=d0"
    qemu-system-aarch64 -M virt -m 256M -display none $nv \
        -serial "tcp:127.0.0.1:$sp,server,nowait" -qmp "tcp:127.0.0.1:$qp,server,nowait" &
    local q=$!
    timeout 120 $PY -u scripts/lib/cell-keys.py "$sp" "$qp" "$W" "claimdisk nvme" "vfsformat v1" > "$W/$tag-fa.log" 2>&1
    kill "$q" 2> /dev/null; wait "$q" 2> /dev/null
    local code="$(clean "$W/$tag-fa.log" | sed -n 's/^vfsformat: to go ahead, type: vfsformat v1 yes \([0-9]*\)$/\1/p' | head -1)"
    [ -n "$code" ] || { clean "$W/$tag-fa.log" | tail -25; echo "vfsformat code missing ($tag)"; return 1; }
    qemu-system-aarch64 -M virt -m 256M -display none $nv \
        -serial "tcp:127.0.0.1:$sp,server,nowait" -qmp "tcp:127.0.0.1:$qp,server,nowait" &
    q=$!
    timeout 120 $PY -u scripts/lib/cell-keys.py "$sp" "$qp" "$W" "vfsformat v1 yes $code" "sync" > "$W/$tag-fb.log" 2>&1
    kill "$q" 2> /dev/null; wait "$q" 2> /dev/null
}

echo "  --- boot 0: format 16 MiB NVMe disks for Node A & Node B ---"
format_nvme "$W/nvme-a.img" 6510 6511 "sync-a" || exit 1
format_nvme "$W/nvme-b.img" 6512 6513 "sync-b" || exit 1

FW_A="-fw_cfg name=opt/afrisovera/test-grants,string=1 -fw_cfg name=opt/afrisovera/test-sync-sk,file=$W/keys/a.sk -fw_cfg name=opt/afrisovera/test-sync-peers,file=$W/keys/a.peers -fw_cfg name=opt/afrisovera/test-sync-conf,file=$W/keys/sync.conf -fw_cfg name=opt/afrisovera/test-sync-sealkey,file=$W/keys/seal.key"
FW_B="-fw_cfg name=opt/afrisovera/test-grants,string=1 -fw_cfg name=opt/afrisovera/test-sync-sk,file=$W/keys/b.sk -fw_cfg name=opt/afrisovera/test-sync-peers,file=$W/keys/b.peers -fw_cfg name=opt/afrisovera/test-sync-conf,file=$W/keys/sync.conf -fw_cfg name=opt/afrisovera/test-sync-sealkey,file=$W/keys/seal.key -fw_cfg name=opt/afrisovera/test-sc8b-cert,file=$W/keys/cert.der -fw_cfg name=opt/afrisovera/test-sc8b-key,file=$W/keys/key.der -fw_cfg name=opt/afrisovera/test-sc8b-drivekey,file=$W/keys/drive.key -fw_cfg name=opt/afrisovera/test-mail-cert,file=$W/keys/cert.der -fw_cfg name=opt/afrisovera/test-mail-key,file=$W/keys/key.der -fw_cfg name=opt/afrisovera/test-mail-dkim,file=$W/keys/dkim.ed25519 -fw_cfg name=opt/afrisovera/test-mail-domains,file=$W/keys/domains.conf -fw_cfg name=opt/afrisovera/test-mail-users,file=$W/keys/users.auth"

cat > "$W/drv_helper.py" << 'PYHELP'
import importlib.util, os, socket, time

spec = importlib.util.spec_from_file_location("shell_demo", os.path.join("scripts", "shell-demo.py"))
sd = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sd)

def drain_to(s, buf, tgt, timeout=90):
    dl = time.time() + timeout
    while True:
        idx = buf.find(tgt)
        if idx >= 0:
            end = idx + len(tgt)
            out = bytes(buf[:end])
            del buf[:end]
            return out
        left = dl - time.time()
        assert left > 0, f"timeout waiting {tgt!r} tail={bytes(buf[-500:])!r}"
        s.settimeout(min(1.0, left))
        try:
            ch = s.recv(4096)
        except socket.timeout:
            continue
        assert ch, f"serial EOF waiting {tgt!r} tail={bytes(buf[-500:])!r}"
        buf.extend(ch)

def wait_pattern(s, buf, acc, pat, timeout=45):
    dl = time.time() + timeout
    while True:
        idx = buf.find(pat)
        if idx >= 0:
            end = idx + len(pat)
            out = bytes(buf[:end])
            acc.extend(out)
            del buf[:end]
            return out
        left = dl - time.time()
        assert left > 0, f"timeout waiting {pat!r} tail={bytes(buf[-500:])!r}"
        s.settimeout(min(1.0, left))
        try:
            ch = s.recv(4096)
        except socket.timeout:
            continue
        assert ch, f"serial EOF waiting {pat!r} tail={bytes(buf[-500:])!r}"
        buf.extend(ch)

def wait_all(s, buf, acc, pats, timeout=45):
    dl = time.time() + timeout
    while True:
        if all(p in buf for p in pats):
            acc.extend(buf)
            out = bytes(buf)
            buf.clear()
            return out
        left = dl - time.time()
        assert left > 0, f"timeout waiting all {pats!r} tail={bytes(buf[-500:])!r}"
        s.settimeout(min(1.0, left))
        try:
            ch = s.recv(4096)
        except socket.timeout:
            continue
        assert ch, f"serial EOF waiting all {pats!r} tail={bytes(buf[-500:])!r}"
        buf.extend(ch)
PYHELP

start_dual_vms() {
    local tag="$1" drop_bytes="$2" drop_flag="$3" extra_fw_b="${4:-}"
    PA="$W/$tag-a.port"; PB="$W/$tag-b.port"; RDY="$W/$tag.ready"; STOP="$W/$tag.stop"
    rm -f "$PA" "$PB" "$RDY" "$STOP"
    local dargs=""
    [ "$drop_bytes" -gt 0 ] && dargs="--drop-once-bytes $drop_bytes --drop-flag $drop_flag"
    $PY -u scripts/afrisync-bridge.py --mode dual "$PA" "$PB" "$RDY" "$STOP" $dargs > "$W/$tag.bridge.log" 2>&1 &
    BR_PID=$!
    for _ in $(seq 1 40); do [ -s "$PA" ] && [ -s "$PB" ] && break; sleep 0.1; done
    local WPA="$(cat "$PA" 2>/dev/null)" WPB="$(cat "$PB" 2>/dev/null)"
    [ -n "$WPA" ] && [ -n "$WPB" ] || { echo "dual bridge failed ($tag)"; return 1; }
    qemu-system-aarch64 -M virt -m 256M -display none -drive file="$W/nvme-a.img",if=none,format=raw,id=d0 -device nvme,serial=synca,drive=d0 \
        $FW_A -netdev socket,id=n0,connect=127.0.0.1:"$WPA" -device virtio-net-device,netdev=n0 \
        -serial tcp:127.0.0.1:6514,server,nowait -qmp tcp:127.0.0.1:6515,server,nowait &
    QPID_A=$!
    qemu-system-aarch64 -M virt -m 256M -display none -drive file="$W/nvme-b.img",if=none,format=raw,id=d0 -device nvme,serial=syncb,drive=d0 \
        $FW_B $extra_fw_b -netdev socket,id=n0,connect=127.0.0.1:"$WPB" -device virtio-net-device,netdev=n0 \
        -serial tcp:127.0.0.1:6516,server,nowait -qmp tcp:127.0.0.1:6517,server,nowait &
    QPID_B=$!
}

stop_dual_vms() {
    local tag="$1"
    touch "$W/$tag.stop"
    kill "${QPID_A:-}" "${QPID_B:-}" "${BR_PID:-}" 2> /dev/null || true
    wait "${QPID_A:-}" "${QPID_B:-}" "${BR_PID:-}" 2> /dev/null || true
    QPID_A=""; QPID_B=""; BR_PID=""
}

fail=0
_f() { echo "  FAIL: $1"; fail=1; }

# ---- Boot 1: Initial Sync + 1-Chunk Delta + Co-hosted Host ----
echo "  --- boot 1: 2-VM Noise KK initial sync + delta + selftest + co-hosted host ---"
start_dual_vms b1 0 ""
timeout 240 $PY - "$W" 6514 6516 "$W/b1-a.log" "$W/b1-b.log" << 'PYB1'
import importlib.util, re, sys
w, sa_port, sb_port, loga, logb = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4], sys.argv[5]
spec = importlib.util.spec_from_file_location("drv_helper", f"{w}/drv_helper.py")
h = importlib.util.module_from_spec(spec); spec.loader.exec_module(h)
drain_to, wait_pattern, sd = h.drain_to, h.wait_pattern, h.sd

sa = sd.connect_serial(sa_port, ceiling=120)
sb = sd.connect_serial(sb_port, ceiling=120)
ba, bb, acca, accb = bytearray(), bytearray(), bytearray(), bytearray()
def send_a(cmd, t=60):
    sa.sendall(cmd.encode() + b"\n"); out = drain_to(sa, ba, sd.PROMPT, t); acca.extend(out); return out
def send_b(cmd, t=60):
    sb.sendall(cmd.encode() + b"\n"); out = drain_to(sb, bb, sd.PROMPT, t); accb.extend(out); return out

try:
    acca.extend(drain_to(sa, ba, sd.PROMPT, 120))
    accb.extend(drain_to(sb, bb, sd.PROMPT, 120))

    for c in ["claimdisk nvme", "vfsmount v1", "afrisync seed", "afrisync seed data", "afrisync selftest", "afriwall enable"]:
        send_a(c)
    for c in ["claimdisk nvme", "vfsmount v1", "afrisync seed", "afrihostseed sc8b", "afrimailseed", "afrisync selftest", "afriwall enable"]:
        send_b(c)

    sb.sendall(b"afrisync serve\n")
    wait_pattern(sb, bb, accb, b"[afri-sync] listening :51822", 45)

    send_a("afrisync push", 90)
    wait_pattern(sb, bb, accb, b"committed backup/notes.txt", 45)

    send_a("afrisync seed mutate1", 60)
    send_a("afrisync push", 90)
    wait_pattern(sb, bb, accb, b"committed backup/photo.bin", 45)
    va = send_a("afrisync verify", 60)

    sb.sendall(b"\x03")
    accb.extend(drain_to(sb, bb, sd.PROMPT, 30))
    vb = send_b("afrisync verify", 60)
    ha = [(s, x.replace(b"\r", b"").replace(b"\n", b"")[:64]) for s, x in re.findall(rb"verify backup/photo\.bin size=(\d+) sha256=([0-9a-f\r\n]{64,68})", va)]
    hb = [(s, x.replace(b"\r", b"").replace(b"\n", b"")[:64]) for s, x in re.findall(rb"verify backup/photo\.bin size=(\d+) sha256=([0-9a-f\r\n]{64,68})", vb)]
    assert ha and ha == hb, f"photo.bin mismatch A={ha} B={hb}"

    sb.sendall(b"afrisync serve host\n")
    h.wait_all(sb, bb, accb, [
        b"[afri-sync] listening :51822",
        b"[afri-httpd] listening :443 TLS 1.3",
        b"[afri-mail] listening :465 SMTPS",
        b"[afri-dns] listening udp:53",
    ], 45)
    sb.sendall(b"\x03")
    accb.extend(drain_to(sb, bb, sd.PROMPT, 30))

    send_a("sync"); send_b("sync")
finally:
    acca.extend(ba); accb.extend(bb)
    open(loga, "wb").write(bytes(acca)); open(logb, "wb").write(bytes(accb))
    try: sa.close()
    except Exception: pass
    try: sb.close()
    except Exception: pass
PYB1
B1_RC=$?
stop_dual_vms b1
S1A="$(clean "$W/b1-a.log")"; S1B="$(clean "$W/b1-b.log")"
if [ "$B1_RC" -ne 0 ]; then
    _f "boot 1 exited $B1_RC"
    echo "  === b1-b tail ==="; printf '%s\n' "$S1B" | tail -35
fi
grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$S1A$S1B" && _f "boot 1 kernel panicked"
grep -aq '\[afri-sync\] selftest PASS' <<< "$S1B" || _f "boot 1 selftest PASS missing"
grep -aq '\[afri-sync\] clusterkeys write/list refused E_PERM' <<< "$S1B" || _f "boot 1 clusterkeys E_PERM missing"
grep -aq '\[afri-sync\] drive \.tokens\.db refused' <<< "$S1B" || _f "boot 1 .tokens.db refusal missing"
grep -aq '\[afri-sync\] delta file=photo\.bin wants=8/8' <<< "$S1B" || _f "boot 1 initial 8/8 wants missing"
grep -aq '\[afri-sync\] delta file=photo\.bin wants=1/8' <<< "$S1B" || _f "boot 1 mutate1 delta wants=1/8 missing"
grep -aq '\[afri-sync\] push file=photo\.bin sent_chunks=1 status=OK' <<< "$S1A" || _f "boot 1 sent_chunks=1 missing"
grep -aqE '^\[afrisync\] 4 ended; sockets open 0/0/0; s3_open 0; frames ([0-9]+)->\1 \(ok\)$' <<< "$S1B" || _f "boot 1 host 4-daemon socket/frame leak"

# ---- Boot 2: Mid-Transfer Drop + Orphan Sweep + Atomic Rename + AFSC Seal + Cold Reboot ----
echo "  --- boot 2: mid-transfer drop (3/8 chunks) + orphan sweep + atomic rename + seal_at_rest ---"
DROP_FLAG="$W/drop.armed"
start_dual_vms b2 205000 "$DROP_FLAG"
timeout 240 $PY - "$W" 6514 6516 "$DROP_FLAG" "$W/b2-a.log" "$W/b2-b.log" << 'PYB2'
import importlib.util, os, re, sys
w, sa_port, sb_port, drop_flag, loga, logb = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4], sys.argv[5], sys.argv[6]
spec = importlib.util.spec_from_file_location("drv_helper", f"{w}/drv_helper.py")
h = importlib.util.module_from_spec(spec); spec.loader.exec_module(h)
drain_to, wait_pattern, sd = h.drain_to, h.wait_pattern, h.sd

sa = sd.connect_serial(sa_port, ceiling=120)
sb = sd.connect_serial(sb_port, ceiling=120)
ba, bb, acca, accb = bytearray(), bytearray(), bytearray(), bytearray()
def send_a(cmd, t=60):
    sa.sendall(cmd.encode() + b"\n"); out = drain_to(sa, ba, sd.PROMPT, t); acca.extend(out); return out
def send_b(cmd, t=60):
    sb.sendall(cmd.encode() + b"\n"); out = drain_to(sb, bb, sd.PROMPT, t); accb.extend(out); return out

try:
    acca.extend(drain_to(sa, ba, sd.PROMPT, 120))
    accb.extend(drain_to(sb, bb, sd.PROMPT, 120))

    for c in ["claimdisk nvme", "vfsmount v1", "afriwall enable"]:
        send_a(c); send_b(c)

    v_pre = send_b("afrisync verify", 60)
    h_pre = [(s, x.replace(b"\r", b"").replace(b"\n", b"")[:64]) for s, x in re.findall(rb"verify backup/photo\.bin size=(\d+) sha256=([0-9a-f\r\n]{64,68})", v_pre)]
    assert h_pre

    send_a("afrisync seed mutate2", 60)
    open(drop_flag, "w").write("1\n")
    sb.sendall(b"afrisync serve\n")
    wait_pattern(sb, bb, accb, b"[afri-sync] listening :51822", 45)
    drop_out = send_a("afrisync push", 90)
    assert b"push exit 1" in drop_out or b"afrisync] 1 ended" in drop_out, drop_out[-300:]
    if os.path.exists(drop_flag):
        os.remove(drop_flag)

    sb.sendall(b"\x03")
    accb.extend(drain_to(sb, bb, sd.PROMPT, 30))
    v_mid = send_b("afrisync verify", 60)
    h_mid = [(s, x.replace(b"\r", b"").replace(b"\n", b"")[:64]) for s, x in re.findall(rb"verify backup/photo\.bin size=(\d+) sha256=([0-9a-f\r\n]{64,68})", v_mid)]
    assert h_mid == h_pre, f"torn file! pre={h_pre} mid={h_mid}"

    sb.sendall(b"afrisync serve\n")
    wait_pattern(sb, bb, accb, b"[afri-sync] swept orphan", 45)
    wait_pattern(sb, bb, accb, b"[afri-sync] listening :51822", 45)
    ok_out = send_a("afrisync push", 90)
    assert b"push exit 0" in ok_out, ok_out[-300:]
    wait_pattern(sb, bb, accb, b"committed backup/photo.bin", 45)

    seal_out = send_a("afrisync push seal", 90)
    assert b"push exit 0" in seal_out, seal_out[-300:]
    wait_pattern(sb, bb, accb, b"committed backup/notes.txt", 45)

    sb.sendall(b"\x03")
    accb.extend(drain_to(sb, bb, sd.PROMPT, 30))
    send_a("sync"); send_b("sync")
finally:
    acca.extend(ba); accb.extend(bb)
    open(loga, "wb").write(bytes(acca)); open(logb, "wb").write(bytes(accb))
    try: sa.close()
    except Exception: pass
    try: sb.close()
    except Exception: pass
PYB2
B2_RC=$?
stop_dual_vms b2
S2A="$(clean "$W/b2-a.log")"; S2B="$(clean "$W/b2-b.log")"
if [ "$B2_RC" -ne 0 ]; then
    _f "boot 2 exited $B2_RC"
    echo "  === b2-b tail ==="; printf '%s\n' "$S2B" | tail -35
fi
grep -aq '\[afri-sync\] swept orphan ' <<< "$S2B" || _f "boot 2 missing orphan sweep log"
grep -aqE '^\[afrisync\] 1 ended; sockets open 0/0/0; s3_open 0; frames ([0-9]+)->\1 \(ok\)$' <<< "$S2B" || _f "boot 2 socket/frame leak"

echo "  --- boot 2B: cold reboot verify AFSC sealed persistence + 0-delta AEAD decrypt ---"
start_dual_vms b2b 0 ""
timeout 180 $PY - "$W" 6514 6516 "$W/b2b-a.log" "$W/b2b-b.log" << 'PYB2B'
import importlib.util, sys
w, sa_port, sb_port, loga, logb = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4], sys.argv[5]
spec = importlib.util.spec_from_file_location("drv_helper", f"{w}/drv_helper.py")
h = importlib.util.module_from_spec(spec); spec.loader.exec_module(h)
drain_to, wait_pattern, sd = h.drain_to, h.wait_pattern, h.sd

sa = sd.connect_serial(sa_port, ceiling=120)
sb = sd.connect_serial(sb_port, ceiling=120)
ba, bb, acca, accb = bytearray(), bytearray(), bytearray(), bytearray()
def send_a(cmd, t=60):
    sa.sendall(cmd.encode() + b"\n"); out = drain_to(sa, ba, sd.PROMPT, t); acca.extend(out); return out
def send_b(cmd, t=60):
    sb.sendall(cmd.encode() + b"\n"); out = drain_to(sb, bb, sd.PROMPT, t); accb.extend(out); return out

try:
    acca.extend(drain_to(sa, ba, sd.PROMPT, 120))
    accb.extend(drain_to(sb, bb, sd.PROMPT, 120))
    for c in ["claimdisk nvme", "vfsmount v1", "afriwall enable"]:
        send_a(c); send_b(c)

    vb = send_b("afrisync verify", 60)
    assert b"verify backup/photo.bin size=524584 " in vb, vb
    assert b"verify backup/notes.txt size=4133 " in vb, vb

    sb.sendall(b"afrisync serve\n")
    wait_pattern(sb, bb, accb, b"[afri-sync] listening :51822", 45)
    out = send_a("afrisync push seal", 90)
    assert b"push exit 0" in out, out
    h.wait_all(sb, bb, accb, [
        b"delta file=photo.bin wants=0/8",
        b"delta file=notes.txt wants=0/1",
    ], 45)

    sb.sendall(b"\x03")
    accb.extend(drain_to(sb, bb, sd.PROMPT, 30))
    send_a("sync"); send_b("sync")
finally:
    acca.extend(ba); accb.extend(bb)
    open(loga, "wb").write(bytes(acca)); open(logb, "wb").write(bytes(accb))
    try: sa.close()
    except Exception: pass
    try: sb.close()
    except Exception: pass
PYB2B
B2B_RC=$?
stop_dual_vms b2b
S2BA="$(clean "$W/b2b-a.log")"; S2BB="$(clean "$W/b2b-b.log")"
[ "$B2B_RC" -eq 0 ] || _f "boot 2B exited $B2B_RC"
GAP="$(grep -aoE '^\[afrisync\] max tick gap: [0-9]+ us$' <<< "$S2BB" | grep -oE '[0-9]+' | head -1)"
[ -n "$GAP" ] && [ "$GAP" -le 50000 ] || _f "boot 2B tick gap ${GAP:-missing} > 50000 us"
grep -aqE '^\[afrisync\] 1 ended; sockets open 0/0/0; s3_open 0; frames ([0-9]+)->\1 \(ok\)$' <<< "$S2BB" || _f "boot 2B socket/frame leak"

# ---- Boot 3: vfs1-trial ReadOnly + fill75 NoSpace25Pct ----
echo "  --- boot 3A: vfs1-trial read-only refuses writes (ReadOnly) ---"
start_dual_vms b3ro 0 "" "-fw_cfg name=opt/afrisovera/vfs1-trial,string=1"
timeout 180 $PY - "$W" 6514 6516 "$W/b3ro-a.log" "$W/b3ro-b.log" << 'PYB3RO'
import importlib.util, sys
w, sa_port, sb_port, loga, logb = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4], sys.argv[5]
spec = importlib.util.spec_from_file_location("drv_helper", f"{w}/drv_helper.py")
h = importlib.util.module_from_spec(spec); spec.loader.exec_module(h)
drain_to, wait_pattern, sd = h.drain_to, h.wait_pattern, h.sd
sa = sd.connect_serial(sa_port, ceiling=120); sb = sd.connect_serial(sb_port, ceiling=120)
ba, bb, acca, accb = bytearray(), bytearray(), bytearray(), bytearray()
try:
    acca.extend(drain_to(sa, ba, sd.PROMPT, 120)); accb.extend(drain_to(sb, bb, sd.PROMPT, 120))
    for c in ["claimdisk nvme", "vfsmount v1", "afriwall enable"]:
        sa.sendall(c.encode() + b"\n"); acca.extend(drain_to(sa, ba, sd.PROMPT, 60))
        sb.sendall(c.encode() + b"\n"); accb.extend(drain_to(sb, bb, sd.PROMPT, 60))
    sb.sendall(b"afrisync serve\n")
    wait_pattern(sb, bb, accb, b"[afri-sync] listening :51822", 45)
    sa.sendall(b"afrisync push\n")
    out = drain_to(sa, ba, sd.PROMPT, 90); acca.extend(out)
    assert b"push exit 1" in out, out
    sb.sendall(b"\x03"); accb.extend(drain_to(sb, bb, sd.PROMPT, 30))
finally:
    acca.extend(ba); accb.extend(bb)
    open(loga, "wb").write(bytes(acca)); open(logb, "wb").write(bytes(accb))
    try: sa.close()
    except Exception: pass
    try: sb.close()
    except Exception: pass
PYB3RO
B3RO_RC=$?
stop_dual_vms b3ro
S3ROB="$(clean "$W/b3ro-b.log")"
[ "$B3RO_RC" -eq 0 ] || _f "boot 3A exited $B3RO_RC"
grep -aq 'status=ReadOnly' <<< "$S3ROB" || _f "boot 3A ReadOnly status missing"

echo "  --- boot 3B: fill75 25% free-space floor refuses writes (NoSpace25Pct) ---"
start_dual_vms b3sp 0 ""
timeout 180 $PY - "$W" 6514 6516 "$W/b3sp-a.log" "$W/b3sp-b.log" << 'PYB3SP'
import importlib.util, sys
w, sa_port, sb_port, loga, logb = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4], sys.argv[5]
spec = importlib.util.spec_from_file_location("drv_helper", f"{w}/drv_helper.py")
h = importlib.util.module_from_spec(spec); spec.loader.exec_module(h)
drain_to, wait_pattern, sd = h.drain_to, h.wait_pattern, h.sd
sa = sd.connect_serial(sa_port, ceiling=120); sb = sd.connect_serial(sb_port, ceiling=120)
ba, bb, acca, accb = bytearray(), bytearray(), bytearray(), bytearray()
try:
    acca.extend(drain_to(sa, ba, sd.PROMPT, 120)); accb.extend(drain_to(sb, bb, sd.PROMPT, 120))
    for c in ["claimdisk nvme", "vfsmount v1", "afriwall enable"]:
        sa.sendall(c.encode() + b"\n"); acca.extend(drain_to(sa, ba, sd.PROMPT, 60))
        sb.sendall(c.encode() + b"\n"); accb.extend(drain_to(sb, bb, sd.PROMPT, 60))
    sb.sendall(b"afrisync seed fill75\n"); accb.extend(drain_to(sb, bb, sd.PROMPT, 60))
    sb.sendall(b"afrisync serve\n")
    wait_pattern(sb, bb, accb, b"[afri-sync] listening :51822", 45)
    sa.sendall(b"afrisync push\n")
    out = drain_to(sa, ba, sd.PROMPT, 90); acca.extend(out)
    assert b"push exit 1" in out, out
    sb.sendall(b"\x03"); accb.extend(drain_to(sb, bb, sd.PROMPT, 30))
finally:
    acca.extend(ba); accb.extend(bb)
    open(loga, "wb").write(bytes(acca)); open(logb, "wb").write(bytes(accb))
    try: sa.close()
    except Exception: pass
    try: sb.close()
    except Exception: pass
PYB3SP
B3SP_RC=$?
stop_dual_vms b3sp
S3SPB="$(clean "$W/b3sp-b.log")"
[ "$B3SP_RC" -eq 0 ] || _f "boot 3B exited $B3SP_RC"
grep -aq 'status=NoSpace25Pct' <<< "$S3SPB" || _f "boot 3B NoSpace25Pct status missing"

# ---- Boot 4: Negative Host Peer Controls ----
echo "  --- boot 4: negative peer controls (unpaired Noise KK, traversal/.sync_tmp/.tokens.db, tampered chunk, StaleEpoch) ---"
format_nvme "$W/nvme-neg.img" 6518 6519 "sync-neg" || exit 1
PN="$W/neg.port"; GN="$W/neg.go"; DN="$W/neg.done"; FN="$W/neg.fail"
$PY -u scripts/afrisync-bridge.py --mode neg "$PN" "$GN" "$DN" "$FN" "$B_PK" "$A_SK" > "$W/neg.peer.log" 2>&1 &
BR_PID=$!
for _ in $(seq 1 40); do [ -s "$PN" ] && break; sleep 0.1; done
WNPORT="$(cat "$PN" 2>/dev/null)"
[ -n "$WNPORT" ] || { echo "PC AFRISYNC TEST FAILED (neg port)"; exit 1; }
qemu-system-aarch64 -M virt -m 256M -display none -drive file="$W/nvme-neg.img",if=none,format=raw,id=d0 -device nvme,serial=syncneg,drive=d0 \
    $FW_B -netdev socket,id=n0,connect=127.0.0.1:"$WNPORT" -device virtio-net-device,netdev=n0 \
    -serial tcp:127.0.0.1:6520,server,nowait -qmp tcp:127.0.0.1:6521,server,nowait &
QPID_B=$!

timeout 180 $PY - "$W" 6520 "$GN" "$DN" "$FN" "$W/b4-neg.log" << 'PYB4'
import importlib.util, os, socket, sys, time
w, sp, gofile, donefile, failfile, logp = sys.argv[1], int(sys.argv[2]), sys.argv[3], sys.argv[4], sys.argv[5], sys.argv[6]
spec = importlib.util.spec_from_file_location("drv_helper", f"{w}/drv_helper.py")
h = importlib.util.module_from_spec(spec); spec.loader.exec_module(h)
drain_to, wait_pattern, sd = h.drain_to, h.wait_pattern, h.sd
s = sd.connect_serial(sp, ceiling=120)
b, acc = bytearray(), bytearray()
try:
    acc.extend(drain_to(s, b, sd.PROMPT, 120))
    for cmd in ["claimdisk nvme", "vfsmount v1", "afrisync seed", "afriwall enable"]:
        s.sendall(cmd.encode() + b"\n"); acc.extend(drain_to(s, b, sd.PROMPT, 60))
    s.sendall(b"afrisync serve\n")
    wait_pattern(s, b, acc, b"[afri-sync] listening :51822", 45)
    open(gofile, "w").write("1\n")
    dl = time.time() + 120
    while time.time() < dl and not os.path.exists(donefile) and not os.path.exists(failfile):
        s.settimeout(0.2)
        try:
            ch = s.recv(4096)
            if ch: acc.extend(ch)
        except socket.timeout:
            pass
    s.sendall(b"\x03"); acc.extend(drain_to(s, b, sd.PROMPT, 30))
    assert os.path.exists(donefile) and not os.path.exists(failfile)
finally:
    acc.extend(b)
    open(logp, "wb").write(bytes(acc))
    try: s.close()
    except Exception: pass
PYB4
B4_RC=$?
kill "$QPID_B" "$BR_PID" 2> /dev/null || true
wait "$QPID_B" "$BR_PID" 2> /dev/null || true
QPID_B=""; BR_PID=""
sed 's/^/  | /' "$W/neg.peer.log"
S4="$(clean "$W/b4-neg.log")"
if [ "$B4_RC" -ne 0 ]; then
    _f "boot 4 exited $B4_RC"
    echo "  === b4 tail ==="; printf '%s\n' "$S4" | tail -35
fi
grep -aq '\[afri-sync\] noise kk handshake rejected' <<< "$S4" || _f "boot 4 unpaired Noise KK reject missing"
grep -aq '\[afri-sync\] manifest path rejected' <<< "$S4" || _f "boot 4 traversal/dotfile path reject missing"
grep -aq '\[afri-sync\] commit ack status=HashMismatch' <<< "$S4" || _f "boot 4 HashMismatch missing"
grep -aq '\[afri-sync\] stale epoch rejected' <<< "$S4" || _f "boot 4 StaleEpoch reject missing"
grep -aq 'committed .*tamper\.bin' <<< "$S4" && _f "tamper.bin should never be committed"
grep -aqE '^\[afrisync\] 1 ended; sockets open 0/0/0; s3_open 0; frames ([0-9]+)->\1 \(ok\)$' <<< "$S4" || _f "boot 4 socket/frame leak"

if [ "$fail" -eq 0 ]; then
    echo "PC AFRISYNC TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC AFRISYNC TEST FAILED"
exit 1
