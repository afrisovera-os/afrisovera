#!/usr/bin/env bash
# pc-afriadmin: Wave 13D Slice W13-4 (SC-9 Deterministic Preview-and-Confirm AI Server Admin).
#
# Verifies:
#   1. Deterministic selftest: OverPrivileged (/system, /etc/afrihost/tls, *.evil.test,
#      FullWan, raw_sockets=true), RamCapExceeded (>85%), QuotaExceeded (>80% free / <25% floor) fail closed.
#   2. Unconfirmed `propose`/`preview` writes 0 files (`site.conf` unchanged).
#   3. Settings -> Cloud -> Setup Server UI Confirm & Rollback in both `en` and `qps`
#      (`desk verify` 0 rows, `desk lang check` + `desk lang fit` 0 problems),
#      plus atomic `/etc/afrihost.prev/` <-> `/etc/afrihost/` directory swap preserving `/srv/drive` user files.
#   4. Trial boot (`-fw_cfg name=opt/afrisovera/vfs1-trial,string=1`) refuses `confirm` and `rollback`.
set -u
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"

echo "== pc-afriadmin: SC-9 Preview-and-Confirm AI Server Admin, UI Confirm/Rollback, & Atomic Swap =="
$PY tools/lang/pseudo.py --check || { echo "PC AFRIADMIN TEST FAILED (pseudo check)"; exit 1; }
$PY tools/lang/literals.py || { echo "PC AFRIADMIN TEST FAILED (literals)"; exit 1; }

BL="$(mktemp)"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
if [ ! -r "$PC_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    rm -f "$BL"
    echo "PC AFRIADMIN TEST FAILED (build mansa-pc)"
    exit 1
fi
rm -f "$BL"

export PC_CPU="${PC_CPU:-max}"
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"

W="$(mktemp -d "$T/pc-afriadmin.XXXXXX")"
IMG="$W/nvme.img"
head -c 16777216 /dev/zero > "$IMG"
NVME="-drive file=$IMG,if=none,format=raw,id=d0 -device nvme,serial=afriadmin9,drive=d0"
mkdir -p "$W/tls"
openssl genpkey -algorithm ED25519 -out "$W/tls/key.pem" 2>/dev/null
openssl pkcs8 -topk8 -nocrypt -in "$W/tls/key.pem" -outform DER -out "$W/tls/key.der" 2>/dev/null
openssl req -new -x509 -key "$W/tls/key.pem" -subj "/CN=afrisovera.local" -days 365 -out "$W/tls/cert.pem" 2>/dev/null
openssl x509 -in "$W/tls/cert.pem" -outform DER -out "$W/tls/cert.der" 2>/dev/null
head -c 32 /dev/zero > "$W/tls/drive.key"
FW_FLAGS="-fw_cfg name=opt/afrisovera/test-grants,string=1 -fw_cfg name=opt/afrisovera/test-sc8b-cert,file=$W/tls/cert.der -fw_cfg name=opt/afrisovera/test-sc8b-key,file=$W/tls/key.der -fw_cfg name=opt/afrisovera/test-sc8b-drivekey,file=$W/tls/drive.key"

echo "  --- boot 0: format 16 MiB NVMe ---"
qemu-system-aarch64 -M virt -m 256M -display none $NVME \
    -serial tcp:127.0.0.1:6430,server,nowait -qmp tcp:127.0.0.1:6431,server,nowait &
Q0=$!
timeout 120 $PY -u scripts/lib/cell-keys.py 6430 6431 "$W" "claimdisk nvme" "vfsformat v1" > "$W/b0a.log" 2>&1
kill "$Q0" 2>/dev/null; wait "$Q0" 2>/dev/null
CODE="$(tr -d '\r' < "$W/b0a.log" | sed -n 's/^vfsformat: to go ahead, type: vfsformat v1 yes \([0-9]*\)$/\1/p' | head -1)"
[ -n "$CODE" ] || { rm -rf "$W"; echo "PC AFRIADMIN TEST FAILED (vfsformat code)"; exit 1; }
qemu-system-aarch64 -M virt -m 256M -display none $NVME \
    -serial tcp:127.0.0.1:6430,server,nowait -qmp tcp:127.0.0.1:6431,server,nowait &
Q0=$!
timeout 120 $PY -u scripts/lib/cell-keys.py 6430 6431 "$W" "vfsformat v1 yes $CODE" "sync" > "$W/b0b.log" 2>&1
kill "$Q0" 2>/dev/null; wait "$Q0" 2>/dev/null

echo "  --- boot 1: selftest, OverPrivileged refusal, UI Confirm/Rollback in en & qps, atomic swap ---"
qemu-system-aarch64 -M virt -m 256M -display none $NVME $FW_FLAGS \
    -serial tcp:127.0.0.1:6432,server,nowait -qmp tcp:127.0.0.1:6433,server,nowait &
Q1=$!
timeout 220 $PY -u scripts/lib/cell-keys.py 6432 6433 "$W" \
    "claimdisk nvme" \
    "vfsmount v1" \
    "afrihostseed sc8b" \
    "afriadmin seedbase" \
    "afriadmin selftest" \
    "afriadmin propose domain=app.test;app=static;vfs_scope=/system" \
    "afriadmin propose domain=app.test;app=static;vfs_scope=/etc/afrihost/tls" \
    "afriadmin propose domain=app.test;app=static;egress=full_wan" \
    "afriadmin propose preset 1 previewonly.afrisovera.test" \
    "afriadmin status" \
    "gui" \
    "desk cloud setup" \
    "desk verify" \
    "desk lang qps" \
    "desk cloud setup" \
    "desk verify" \
    "desk lang check" \
    "desk lang fit" \
    "desk lang en" \
    "desk cloud confirm" \
    "afriadmin status" \
    "desk cloud rollback" \
    "afriadmin status" \
    "afriadmin propose preset 1 staged.afrisovera.test" \
    "afriadmin confirm no" \
    "afriadmin confirm yes" \
    "afriadmin status" > "$W/b1.log" 2>&1
kill "$Q1" 2>/dev/null; wait "$Q1" 2>/dev/null

echo "  --- boot 2: trial boot read-only write refusal ---"
qemu-system-aarch64 -M virt -m 256M -display none $NVME $FW_FLAGS \
    -fw_cfg name=opt/afrisovera/vfs1-trial,string=1 \
    -serial tcp:127.0.0.1:6434,server,nowait -qmp tcp:127.0.0.1:6435,server,nowait &
Q2=$!
timeout 150 $PY -u scripts/lib/cell-keys.py 6434 6435 "$W" \
    "claimdisk nvme" \
    "vfsmount v1" \
    "afriadmin propose preset 1 trialblocked.afrisovera.test" \
    "afriadmin confirm yes" \
    "afriadmin rollback" > "$W/b2.log" 2>&1
kill "$Q2" 2>/dev/null; wait "$Q2" 2>/dev/null

clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//'; }
S1="$(clean "$W/b1.log")"
S2="$(clean "$W/b2.log")"

fail=0
_f() { echo "  FAIL: $1"; fail=1; }
grep -aqE 'KERNEL PANIC|panicked' <<< "$S1" && _f "boot 1 panicked"
grep -aqE 'KERNEL PANIC|panicked' <<< "$S2" && _f "boot 2 panicked"
grep -aq "\[afriadmin\] selftest: PASS" <<< "$S1" || _f "selftest did not pass"
[ "$(grep -ac "\[afriadmin\] refused: OverPrivileged" <<< "$S1")" -ge 3 ] || _f "expected >= 3 OverPrivileged refusals"
grep -aq "domain=baseline.afrisovera.local" <<< "$S1" || _f "unconfirmed preview mutated baseline site.conf!"
grep -aq "domain=mybox.afrisovera.local" <<< "$S1" || _f "UI confirm did not apply mybox.afrisovera.local"
grep -aq "\[desk\] cloud: rollback state=3" <<< "$S1" || _f "UI rollback did not transition to state=3"
grep -aq "tls_cert=true drive_docs=true" <<< "$S1" || _f "tls cert or /srv/drive/docs lost across atomic swap!"
grep -aq "\[afriadmin\] confirm refused: pass explicit" <<< "$S1" || _f "confirm without yes was not refused"
grep -aq "domain=staged.afrisovera.test" <<< "$S1" || _f "CLI confirm yes did not apply staged.afrisovera.test"
[ "$(grep -acE '^\[desk\] verify: 0 of [0-9]+ rows differ' <<< "$S1")" -ge 2 ] || _f "desk verify did not report 0 rows differ twice"
grep -aqE '^\[desk\] lang check: .* 0 problem\(s\)' <<< "$S1" || _f "desk lang check reported problems"
grep -aqE '^\[desk\] lang fit: .* 0 (problem\(s\)|too wide)' <<< "$S1" || _f "desk lang fit reported problems"
grep -aq "\[afriadmin\] confirm refused: refused on trial boot" <<< "$S2" || _f "trial boot confirm was not refused"
grep -aq "\[afriadmin\] rollback refused: refused on trial boot" <<< "$S2" || _f "trial boot rollback was not refused"

if [ "$fail" -eq 0 ]; then
    rm -rf "$W"
    echo "PC AFRIADMIN TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC AFRIADMIN TEST FAILED"
exit 1
