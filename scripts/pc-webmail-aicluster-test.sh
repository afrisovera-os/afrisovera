#!/usr/bin/env bash
# pc-webmail-aicluster: Wave 15C Slice W15-3 (SC-8c Dira Webmail /webmail + SC-5 AfriCloud AI Job Router) verification.
#
# Verifies:
#   1. scripts/webmail-aicluster-peer.py --selftest & bash grader selftest (green + negative controls)
#   2. scripts/build-afrihost.sh reproducibility (cmp -s afri-httpd-x86_64.bin <= 1024 KiB, afri-ai-cluster-x86_64.bin <= 384 KiB)
#   3. Boot 0: Format two 16 MiB NVMe disks (Node A & Node B) with AFRIVFS3 (v1())
#   4. Boot 1 (Part A /webmail):
#        - `afrihost webmail` confinement: E_PERM on 127.0.0.1:25, 127.0.0.1:80, 10.0.2.2:80, 1.1.1.1:443,
#          SYS_DNS_A, SYS_DNS_MX, readonly AcmeChallenge write, and E_BADHANDLE on missing Mail VFS handle;
#        - `afrimail host` live TLS 1.3 webmail E2E over loopback 127.0.0.1:{465,993}:
#            :80 -> 308 HTTPS redirect (zero credentials read),
#            :443 unauth -> 401 + exact CSP + zero <script>, disallowed POST -> 405,
#            login cookie HttpOnly; Secure; SameSite=Strict; Path=/webmail; Max-Age=900,
#            missing/tampered CSRF -> 403, CR/LF subject/recipient header injection -> 400,
#            SMTPS send XSS payload -> IMAPS inbox + msg view escaped (&lt;script&gt; &amp; &quot; &#39;),
#            DELETE/EXPUNGE -> 0 messages, logout cookie wipe -> 401, 0/0/0 sockets, frames ok
#   5. Boot 2 (Part A BadCert control):
#        - Mismatched opt/afrisovera/test-mail-cert-sha256 -> HTTP 502 + [afri-httpd] mail tls BadCert
#   6. Boot 3 (Part B SC-5 2-VM Noise KK + UI):
#        - VM-A & VM-B paired Noise KK :51823 (`afriai selftest`, `afriai serve`, `afriai ask 10.0.2.250 ...`,
#          `--bad-digest` -> DigestUntrusted=1, `--over-budget` -> BudgetExceeded=2, bg_workload=true),
#        - Settings -> Cloud 1024x768 UI (`desk cloud open/probe/verify/qps/status/close/lang check/lang fit`)
#   7. Boot 4 (Part B Peer Negative Controls):
#        - Unpaired X25519 peer rejected, wrong model_sha256 -> DigestUntrusted (1),
#          over-budget max_tokens/timeout_ms -> BudgetExceeded (2), valid peer -> AI_JOB_RESP,
#          `afriai serve disabled` -> WorkerDisabled (4), `afriai seed corrupt` -> DigestUntrusted (1)
set -u
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"

clean() { [ -f "$1" ] && tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//'; }

grade_webmail_boot() {
    local S fail=0 gap
    _gf() { echo "  FAIL (webmail): $*"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL (webmail): missing log"; return 1; }
    S="$(clean "$1")"
    grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$S" && _gf "kernel panicked"
    grep -aq '\[afri-httpd\] outbound dial refused E_PERM' <<< "$S" || _gf "outbound dial E_PERM missing"
    grep -aq '\[afri-httpd\] loopback confinement E_PERM (25/80/lan/wan/dns_a/dns_mx/no_mail_vfs)' <<< "$S" \
        || _gf "loopback confinement summary missing"
    grep -aq '\[afri-httpd\] readonly scope write refused E_PERM' <<< "$S" || _gf "readonly Acme write E_PERM missing"
    grep -aq '\[afri-httpd\] webmail login ok' <<< "$S" || _gf "webmail login log missing"
    grep -aq '\[afri-httpd\] webmail send ok' <<< "$S" || _gf "webmail send log missing"
    grep -aq '\[afri-httpd\] webmail delete ok' <<< "$S" || _gf "webmail delete log missing"
    grep -aq '\[afri-httpd\] webmail logout ok' <<< "$S" || _gf "webmail logout log missing"
    grep -aq '\[afri-httpd\] exit 0' <<< "$S" || _gf "afri-httpd exit 0 missing"
    grep -aqE '^\[afrihost\] 2 ended; sockets open 0/0/0; frames in use ([0-9]+) before and \1 after \(ok\)$' <<< "$S" \
        || _gf "afrihost webmail leak"
    grep -aqE '^\[afrimail\] 3 ended; sockets open 0/0/0; frames ([0-9]+)->\1 \(ok\)$' <<< "$S" \
        || _gf "afrimail host leak"
    gap="$(grep -aoE '^\[(afrihost|afrimail)\] max tick gap: [0-9]+ us$' <<< "$S" | grep -oE '[0-9]+' | sort -nr | head -1)"
    [ -n "$gap" ] && [ "$gap" -le 50000 ] || _gf "tick gap ${gap:-missing} > 50000 us"
    return "$fail"
}

grade_badcert_boot() {
    local S fail=0
    _gb() { echo "  FAIL (badcert): $*"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL (badcert): missing log"; return 1; }
    S="$(clean "$1")"
    grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$S" && _gb "kernel panicked"
    grep -aq '\[afri-httpd\] mail tls BadCert' <<< "$S" || _gb "mail tls BadCert log missing"
    grep -aqE '^\[afrimail\] 3 ended; sockets open 0/0/0; frames ([0-9]+)->\1 \(ok\)$' <<< "$S" \
        || _gb "badcert socket/frame leak"
    return "$fail"
}

grade_aicluster_vm() {
    local SA SB fail=0 gap_b
    _ga() { echo "  FAIL (aicluster): $*"; fail=1; }
    [ -r "$1" ] && [ -r "$2" ] || { echo "  FAIL (aicluster): missing vm logs"; return 1; }
    SA="$(clean "$1")"
    SB="$(clean "$2")"
    grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$SA" && _ga "VM-A kernel panicked"
    grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$SB" && _ga "VM-B kernel panicked"
    grep -aq '\[afri-ai\] confinement E_PERM (models_ro/cluster_list/wan/port)' <<< "$SA" || _ga "VM-A confinement log missing"
    grep -aq '\[afri-ai\] confinement E_PERM (models_ro/cluster_list/wan/port)' <<< "$SB" || _ga "VM-B confinement log missing"
    grep -aq '\[afri-ai\] selftest PASS' <<< "$SA" || _ga "VM-A afriai selftest missing"
    grep -aq '\[afri-ai\] selftest PASS' <<< "$SB" || _ga "VM-B afriai selftest missing"
    grep -aq '\[afriai\] spawned mode=1 bg_workload=true' <<< "$SB" || _ga "ZL-1 bg_workload=true missing on VM-B"
    grep -aq '\[afri-ai\] listening :51823 Noise_KK worker_enabled=1' <<< "$SB" || _ga "VM-B listener missing"
    grep -aqE '^\[afri-ai\] job_ok id=[0-9]+ tokens=16 ms=[0-9]+ sha=[0-9a-f]+' <<< "$SB" || _ga "VM-B job_ok missing"
    grep -aqE '^\[afri-ai\] resp_out=[^[:space:]]+' <<< "$SA" || _ga "VM-A resp_out missing"
    grep -aq '\[afri-ai\] peer job_err code=1' <<< "$SA" || _ga "VM-A bad-digest code=1 missing"
    grep -aq '\[afri-ai\] peer job_err code=2' <<< "$SA" || _ga "VM-A over-budget code=2 missing"
    grep -aq '\[afri-ai\] ask unknown peer ip' <<< "$SA" || _ga "VM-A unknown-peer lookup refusal missing"
    grep -aqE '^\[afriai\] 1 ended; sockets open 0/0/0; s3_open 0; frames ([0-9]+)->\1 \(ok\)$' <<< "$SB" \
        || _ga "VM-B socket/frame leak"
    grep -aqE '^\[desk\] verify: 0 of 768 rows differ' <<< "$SB" || _ga "VM-B desk verify failed"
    grep -aqE '^\[desk\] verify: [1-9][0-9]* of ' <<< "$SB" && _ga "VM-B desk verify had stale rows"
    grep -aqE '^\[desk\] lang: qps \(qps \(test\)\),' <<< "$SB" || _ga "VM-B qps switch missing"
    grep -aqE '^\[desk\] cloud cluster: sync (on|off); ai_active (on|off); ai_jobs [1-9][0-9]*; paired_peers [1-9][0-9]*$' <<< "$SB" || _ga "VM-B desk cloud cluster ai_jobs line missing"
    grep -aqE '^\[desk\] lang check: [0-9]+ language\(s\), [0-9]+ ids, 0 problem\(s\)$' <<< "$SB" || _ga "VM-B desk lang check failed"
    grep -aqE '^\[desk\] lang fit: [0-9]+ language\(s\), 0 too wide$' <<< "$SB" || _ga "VM-B desk lang fit failed"
    gap_b="$(grep -aoE '^\[afriai\] max tick gap: [0-9]+ us$' <<< "$SB" | grep -oE '[0-9]+' | head -1)"
    [ -n "$gap_b" ] && [ "$gap_b" -le 50000 ] || _ga "VM-B tick gap ${gap_b:-missing} > 50000 us"
    return "$fail"
}

GREEN_WM='[afri-httpd] outbound dial refused E_PERM
[afri-httpd] loopback confinement E_PERM (25/80/lan/wan/dns_a/dns_mx/no_mail_vfs)
[afri-httpd] readonly scope write refused E_PERM
[afri-httpd] listening :80
[afri-httpd] listening :443 TLS 1.3
[afri-httpd] exit 0
[afrihost] 2 ended; sockets open 0/0/0; frames in use 100 before and 100 after (ok)
[afrihost] max tick gap: 8000 us
[afri-httpd] webmail login ok
[afri-httpd] webmail send ok
[afri-httpd] webmail delete ok
[afri-httpd] webmail logout ok
[afri-httpd] exit 0
[afrimail] 3 ended; sockets open 0/0/0; frames 102->102 (ok)
[afrimail] max tick gap: 9500 us'

GREEN_BAD='[afri-httpd] mail tls BadCert
[afrimail] 3 ended; sockets open 0/0/0; frames 102->102 (ok)'

GREEN_AI_A='[afri-ai] confinement E_PERM (models_ro/cluster_list/wan/port)
[afri-ai] selftest PASS
[afri-ai] resp_out=asili_t0
[afri-ai] peer job_err code=1
[afri-ai] peer job_err code=2
[afri-ai] ask unknown peer ip'

GREEN_AI_B='[afri-ai] confinement E_PERM (models_ro/cluster_list/wan/port)
[afri-ai] selftest PASS
[afriai] spawned mode=1 bg_workload=true
[afri-ai] listening :51823 Noise_KK worker_enabled=1
[afri-ai] job_ok id=1 tokens=16 ms=5 sha=aabbccddeeff
[afriai] 1 ended; sockets open 0/0/0; s3_open 0; frames 80->80 (ok)
[afriai] max tick gap: 9000 us
[desk] verify: 0 of 768 rows differ after a full redraw (0 partial frame(s) drawn before it)
[desk] lang: qps (qps (test)), 108 drafts, 0 in English
[desk] cloud cluster: sync off; ai_active off; ai_jobs 1; paired_peers 1
[desk] lang check: 11 language(s), 108 ids, 0 problem(s)
[desk] lang fit: 11 language(s), 0 too wide'

selftest() {
    local D pass=0 bad=0 n=0
    D="$(mktemp -d "$T/pc-wm-ai-selftest.XXXXXX")" || return 1
    arm_1() {
        local fn="$1" name="$2" exp="$3" txt="$4" got=red
        n=$((n + 1))
        printf '%s\n' "$txt" > "$D/$name.log"
        if "$fn" "$D/$name.log" > "$D/$name.out" 2>&1; then got=green; fi
        if [ "$got" = "$exp" ]; then pass=$((pass + 1)); echo "    arm $name: $got (expected $exp) OK"
        else bad=$((bad + 1)); echo "    arm $name: $got (expected $exp) GRADER BUG"; cat "$D/$name.out"; fi
    }
    arm_2() {
        local name="$1" exp="$2" ta="$3" tb="$4" got=red
        n=$((n + 1))
        printf '%s\n' "$ta" > "$D/$name.a.log"
        printf '%s\n' "$tb" > "$D/$name.b.log"
        if grade_aicluster_vm "$D/$name.a.log" "$D/$name.b.log" > "$D/$name.out" 2>&1; then got=green; fi
        if [ "$got" = "$exp" ]; then pass=$((pass + 1)); echo "    arm $name: $got (expected $exp) OK"
        else bad=$((bad + 1)); echo "    arm $name: $got (expected $exp) GRADER BUG"; cat "$D/$name.out"; fi
    }
    echo "  --- grader selftest (no QEMU) ---"
    arm_1 grade_webmail_boot wm-green green "$GREEN_WM"
    arm_1 grade_webmail_boot wm-no-confinement red "$(grep -v 'loopback confinement' <<< "$GREEN_WM")"
    arm_1 grade_webmail_boot wm-socket-leak red "$(sed 's/0\/0\/0/0\/1\/0/' <<< "$GREEN_WM")"
    arm_1 grade_badcert_boot badcert-green green "$GREEN_BAD"
    arm_1 grade_badcert_boot badcert-missing red "$(grep -v 'BadCert' <<< "$GREEN_BAD")"
    arm_2 ai-green green "$GREEN_AI_A" "$GREEN_AI_B"
    arm_2 ai-no-zl1 red "$GREEN_AI_A" "$(sed 's/bg_workload=true/bg_workload=false/' <<< "$GREEN_AI_B")"
    arm_2 ai-stale-ui red "$GREEN_AI_A" "$(sed 's/0 of 768 rows/2 of 768 rows/' <<< "$GREEN_AI_B")"
    arm_2 ai-zero-jobs red "$GREEN_AI_A" "$(sed 's/ai_jobs 1/ai_jobs 0/' <<< "$GREEN_AI_B")"
    arm_2 ai-no-unknown-peer red "$(grep -v 'ask unknown peer' <<< "$GREEN_AI_A")" "$GREEN_AI_B"
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ] && [ "$pass" -eq "$n" ]
}

echo "== pc-webmail-aicluster: Wave 15C SC-8c /webmail + SC-5 AfriCloud AI Cluster =="
$PY scripts/webmail-aicluster-peer.py --selftest || { echo "PC WEBMAIL AICLUSTER TEST FAILED (peer selftest)"; exit 1; }
selftest || { echo "PC WEBMAIL AICLUSTER TEST FAILED (grader selftest)"; exit 1; }
if [ "${1:-}" = "--selftest" ]; then
    echo "PC WEBMAIL AICLUSTER SELFTEST ONLY; no QEMU run spent"
    exit 0
fi

W="$(mktemp -d "$T/pc-webmail-ai.XXXXXX")"
cleanup() {
    local rc=$?
    for p in "${QPID:-}" "${QPID_A:-}" "${QPID_B:-}" "${PEER_PID:-}" "${BR_PID:-}"; do
        [ -n "$p" ] && kill "$p" 2> /dev/null || true
    done
    [ "$rc" -eq 0 ] && rm -rf "$W"
    exit "$rc"
}
trap cleanup EXIT

if ! bash scripts/build-afrihost.sh "$W/bins"; then
    echo "PC WEBMAIL AICLUSTER TEST FAILED (build-afrihost)"
    exit 1
fi
for bin in afri-httpd-x86_64.bin afri-ai-cluster-x86_64.bin; do
    if ! cmp -s "$W/bins/$bin" "kernel/src/pc/$bin"; then
        echo "  FAIL: kernel/src/pc/$bin differs from canonical build"
        echo "PC WEBMAIL AICLUSTER TEST FAILED (bin reproducibility)"
        exit 1
    fi
done
HTTPD_SZ="$(wc -c < kernel/src/pc/afri-httpd-x86_64.bin | tr -d ' ')"
AI_SZ="$(wc -c < kernel/src/pc/afri-ai-cluster-x86_64.bin | tr -d ' ')"
[ "$HTTPD_SZ" -le $((1024 * 1024)) ] || { echo "afri-httpd $HTTPD_SZ > 1024 KiB"; exit 1; }
[ "$AI_SZ" -le $((384 * 1024)) ] || { echo "afri-ai-cluster $AI_SZ > 384 KiB"; exit 1; }
echo "  repro OK: afri-httpd=${HTTPD_SZ} B (<=1048576), afri-ai-cluster=${AI_SZ} B (<=393216)"

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target/webmail-ai}"
BL="$(mktemp)"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
export PC_EFI="${PC_EFI:-$CARGO_TARGET_DIR/x86_64-unknown-uefi/debug/mansa-pc.efi}"
if [ ! -r "$PC_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    rm -f "$BL"
    echo "PC WEBMAIL AICLUSTER TEST FAILED (build mansa-pc)"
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
openssl genpkey -algorithm ED25519 -out "$W/keys/dkim.pem" 2>/dev/null
openssl pkcs8 -topk8 -nocrypt -in "$W/keys/dkim.pem" -outform DER -out "$W/keys/dkim_pkcs8.der" 2>/dev/null

$PY - "$W/keys" << 'PYKEYS' > "$W/keys/meta.env"
import hashlib, os, sys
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
decoy_pk = X25519PrivateKey.generate().public_key().public_bytes(*raw).hex()
open(f"{d}/a.peers", "w").write(f"{decoy_pk} 10.0.2.249:51823\nv1 {b_pk} 10.0.2.250 4400 1 0003\n")
open(f"{d}/b.peers", "w").write(f"v1 {a_pk} 10.0.2.15 4400 1 0003\n")
open(f"{d}/drive.key", "wb").write(os.urandom(32))
dk = open(f"{d}/dkim_pkcs8.der", "rb").read()
open(f"{d}/dkim.ed25519", "wb").write(dk[-32:])
open(f"{d}/domains.conf", "w").write("local.test\n")
open(f"{d}/users.auth", "wb").write(b"")
open(f"{d}/bad_pin.bin", "wb").write(b"\x5A" * 32)
payload = bytes(((i * 37 + 11) & 0x7F) for i in range(4096))
msha = hashlib.sha256(payload).hexdigest()
print(f"A_SK={a_sk}")
print(f"B_PK={b_pk}")
print(f"MODEL_SHA={msha}")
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
    local code="$(clean "$W/$tag-fa.log" | sed -n 's/^vfsformat: to go ahead, type: vfsformat v1 yes \([0-9]*\)$/\1/p' | head -1)"
    [ -n "$code" ] || { clean "$W/$tag-fa.log" | tail -25; echo "vfsformat code missing ($tag)"; return 1; }
    qemu-system-aarch64 -M virt -m 256M -display none $nv \
        -serial "tcp:127.0.0.1:$sp,server,nowait" -qmp "tcp:127.0.0.1:$qp,server,nowait" &
    q=$!
    timeout 120 $PY -u scripts/lib/cell-keys.py "$sp" "$qp" "$W" "vfsformat v1 yes $code" "sync" > "$W/$tag-fb.log" 2>&1
    kill "$q" 2> /dev/null; wait "$q" 2> /dev/null
}

echo "  --- boot 0: format 16 MiB NVMe disks (Node A & Node B) ---"
format_nvme "$W/nvme-a.img" 6520 6521 "wmai-a" || exit 1
format_nvme "$W/nvme-b.img" 6522 6523 "wmai-b" || exit 1

FW_MAIL="-fw_cfg name=opt/afrisovera/test-grants,string=1 -fw_cfg name=opt/afrisovera/test-sc8b-cert,file=$W/keys/cert.der -fw_cfg name=opt/afrisovera/test-sc8b-key,file=$W/keys/key.der -fw_cfg name=opt/afrisovera/test-sc8b-drivekey,file=$W/keys/drive.key -fw_cfg name=opt/afrisovera/test-mail-cert,file=$W/keys/cert.der -fw_cfg name=opt/afrisovera/test-mail-key,file=$W/keys/key.der -fw_cfg name=opt/afrisovera/test-mail-dkim,file=$W/keys/dkim.ed25519 -fw_cfg name=opt/afrisovera/test-mail-domains,file=$W/keys/domains.conf -fw_cfg name=opt/afrisovera/test-mail-users,file=$W/keys/users.auth"
FW_AI_A="-fw_cfg name=opt/afrisovera/test-grants,string=1 -fw_cfg name=opt/afrisovera/test-ai-sk,file=$W/keys/a.sk -fw_cfg name=opt/afrisovera/test-ai-peers,file=$W/keys/a.peers"
FW_AI_B="-fw_cfg name=opt/afrisovera/test-grants,string=1 -fw_cfg name=opt/afrisovera/test-ai-sk,file=$W/keys/b.sk -fw_cfg name=opt/afrisovera/test-ai-peers,file=$W/keys/b.peers"

cat > "$W/drv.py" << 'PYHELP'
import importlib.util, os, socket, time
spec = importlib.util.spec_from_file_location("shell_demo", os.path.join("scripts", "shell-demo.py"))
sd = importlib.util.module_from_spec(spec); spec.loader.exec_module(sd)
def drain_to(s, buf, tgt, timeout=90):
    dl = time.time() + timeout
    while True:
        idx = buf.find(tgt)
        if idx >= 0:
            end = idx + len(tgt); out = bytes(buf[:end]); del buf[:end]; return out
        left = dl - time.time()
        assert left > 0, f"timeout waiting {tgt!r} tail={bytes(buf[-500:])!r}"
        s.settimeout(min(1.0, left))
        try: ch = s.recv(4096)
        except socket.timeout: continue
        assert ch, f"serial EOF waiting {tgt!r}"
        buf.extend(ch)
def wait_pat(s, buf, acc, pat, timeout=45):
    dl = time.time() + timeout
    while True:
        idx = buf.find(pat)
        if idx >= 0:
            end = idx + len(pat); out = bytes(buf[:end]); acc.extend(out); del buf[:end]; return out
        left = dl - time.time()
        assert left > 0, f"timeout waiting {pat!r} tail={bytes(buf[-500:])!r}"
        s.settimeout(min(1.0, left))
        try: ch = s.recv(4096)
        except socket.timeout: continue
        assert ch, f"serial EOF waiting {pat!r}"
        buf.extend(ch)
def wait_all(s, buf, acc, pats, timeout=45):
    dl = time.time() + timeout
    while True:
        if all(p in buf for p in pats):
            acc.extend(buf); out = bytes(buf); buf.clear(); return out
        left = dl - time.time()
        assert left > 0, f"timeout waiting all {pats!r} tail={bytes(buf[-500:])!r}"
        s.settimeout(min(1.0, left))
        try: ch = s.recv(4096)
        except socket.timeout: continue
        assert ch, f"serial EOF waiting all {pats!r}"
        buf.extend(ch)
PYHELP

fail=0
_f() { echo "  FAIL: $1"; fail=1; }

# ---- Boot 1: Part A /webmail + loopback confinement ----
echo "  --- boot 1: Part A /webmail TLS 1.3 + loopback :465/:993 + confinement + XSS/CSRF/CRLF ---"
PA="$W/b1.port"; GA="$W/b1.go"; DA="$W/b1.done"; FA="$W/b1.fail"
$PY -u scripts/webmail-aicluster-peer.py --mode webmail "$PA" "$GA" "$DA" "$FA" "$W/keys/cert.pem" "alice@local.test" "alice-wm-pw" > "$W/b1.peer.log" 2>&1 &
PEER_PID=$!
for _ in $(seq 1 40); do [ -s "$PA" ] && break; sleep 0.1; done
WP="$(cat "$PA" 2>/dev/null)"
[ -n "$WP" ] || { echo "b1 peer failed to bind"; exit 1; }
qemu-system-aarch64 -M virt -m 256M -display none -drive file="$W/nvme-a.img",if=none,format=raw,id=d0 -device nvme,serial=wma,drive=d0 \
    $FW_MAIL -netdev socket,id=n0,connect=127.0.0.1:"$WP" -device virtio-net-device,netdev=n0 \
    -serial tcp:127.0.0.1:6524,server,nowait -qmp tcp:127.0.0.1:6525,server,nowait &
QPID=$!
timeout 210 $PY - "$W" 6524 "$GA" "$DA" "$FA" > "$W/b1.boot.log" 2>&1 << 'PYB1'
import importlib.util, os, socket, sys, time
w, port, gofile, donefile, failfile = sys.argv[1], int(sys.argv[2]), sys.argv[3], sys.argv[4], sys.argv[5]
spec = importlib.util.spec_from_file_location("drv", f"{w}/drv.py"); h = importlib.util.module_from_spec(spec); spec.loader.exec_module(h)
s = h.sd.connect_serial(port, ceiling=120)
buf, acc = bytearray(), bytearray()
def cmd(c, t=60):
    s.sendall(c.encode() + b"\n"); out = h.drain_to(s, buf, h.sd.PROMPT, t); acc.extend(out); print(out.decode(errors="replace"), end="", flush=True)
try:
    acc.extend(h.drain_to(s, buf, h.sd.PROMPT, 120))
    for c in ["claimdisk nvme", "afrihostseed sc8b", "afrimailseed", "afrimail adduser alice@local.test alice-wm-pw", "afriwall enable"]:
        cmd(c)
    s.sendall(b"afrihost webmail\n")
    out = h.wait_pat(s, buf, acc, b"[afri-httpd] listening :443 TLS 1.3", 45)
    print(out.decode(errors="replace"), end="", flush=True)
    s.sendall(b"\x03")
    out = h.drain_to(s, buf, h.sd.PROMPT, 30); acc.extend(out); print(out.decode(errors="replace"), end="", flush=True)

    s.sendall(b"afrimail host\n")
    out = h.wait_all(s, buf, acc, [b"[afri-httpd] listening :443 TLS 1.3", b"[afri-mail] listening :465 SMTPS + :993 IMAPS TLS 1.3"], 45)
    print(out.decode(errors="replace"), end="", flush=True)
    open(gofile, "w").write("go\n")
    dl = time.time() + 140
    while time.time() < dl:
        if os.path.exists(donefile) or os.path.exists(failfile): break
        s.settimeout(0.2)
        try:
            ch = s.recv(4096)
            if ch: buf.extend(ch); print(ch.decode(errors="replace"), end="", flush=True)
        except socket.timeout: pass
    s.sendall(b"\x03")
    out = h.drain_to(s, buf, h.sd.PROMPT, 30); print(out.decode(errors="replace"), end="", flush=True)
    cmd("sync")
finally:
    s.close()
PYB1
kill "$QPID" 2>/dev/null; wait "$QPID" 2>/dev/null
wait "$PEER_PID" 2>/dev/null; PRC=$?
echo "  --- b1 peer (rc=$PRC) ---"
sed 's/^/  | /' "$W/b1.peer.log"
[ "$PRC" -eq 0 ] && [ -f "$DA" ] && [ ! -f "$FA" ] || _f "boot 1 peer failed"
grade_webmail_boot "$W/b1.boot.log" || _f "boot 1 kernel/confinement check failed"

# ---- Boot 2: Part A BadCert control ----
echo "  --- boot 2: Part A BadCert loopback leaf-pinning refusal ---"
PA="$W/b2.port"; GA="$W/b2.go"; DA="$W/b2.done"; FA="$W/b2.fail"
$PY -u scripts/webmail-aicluster-peer.py --mode badcert "$PA" "$GA" "$DA" "$FA" "$W/keys/cert.pem" "alice@local.test" "alice-wm-pw" > "$W/b2.peer.log" 2>&1 &
PEER_PID=$!
for _ in $(seq 1 40); do [ -s "$PA" ] && break; sleep 0.1; done
WP="$(cat "$PA" 2>/dev/null)"
[ -n "$WP" ] || { echo "b2 peer failed to bind"; exit 1; }
qemu-system-aarch64 -M virt -m 256M -display none -drive file="$W/nvme-a.img",if=none,format=raw,id=d0 -device nvme,serial=wma2,drive=d0 \
    $FW_MAIL -fw_cfg name=opt/afrisovera/test-mail-cert-sha256,file="$W/keys/bad_pin.bin" \
    -netdev socket,id=n0,connect=127.0.0.1:"$WP" -device virtio-net-device,netdev=n0 \
    -serial tcp:127.0.0.1:6526,server,nowait -qmp tcp:127.0.0.1:6527,server,nowait &
QPID=$!
timeout 180 $PY - "$W" 6526 "$GA" "$DA" "$FA" > "$W/b2.boot.log" 2>&1 << 'PYB2'
import importlib.util, os, socket, sys, time
w, port, gofile, donefile, failfile = sys.argv[1], int(sys.argv[2]), sys.argv[3], sys.argv[4], sys.argv[5]
spec = importlib.util.spec_from_file_location("drv", f"{w}/drv.py"); h = importlib.util.module_from_spec(spec); spec.loader.exec_module(h)
s = h.sd.connect_serial(port, ceiling=120)
buf, acc = bytearray(), bytearray()
try:
    acc.extend(h.drain_to(s, buf, h.sd.PROMPT, 120))
    for c in ["claimdisk nvme", "afrimailseed"]:
        s.sendall(c.encode() + b"\n"); h.drain_to(s, buf, h.sd.PROMPT, 60)
    s.sendall(b"afrimail host\n")
    out = h.wait_all(s, buf, acc, [b"[afri-httpd] listening :443 TLS 1.3", b"[afri-mail] listening :465 SMTPS + :993 IMAPS TLS 1.3"], 45)
    print(out.decode(errors="replace"), end="", flush=True)
    open(gofile, "w").write("go\n")
    dl = time.time() + 90
    while time.time() < dl:
        if os.path.exists(donefile) or os.path.exists(failfile): break
        s.settimeout(0.2)
        try:
            ch = s.recv(4096)
            if ch: buf.extend(ch); print(ch.decode(errors="replace"), end="", flush=True)
        except socket.timeout: pass
    s.sendall(b"\x03")
    out = h.drain_to(s, buf, h.sd.PROMPT, 30); print(out.decode(errors="replace"), end="", flush=True)
finally:
    s.close()
PYB2
kill "$QPID" 2>/dev/null; wait "$QPID" 2>/dev/null
wait "$PEER_PID" 2>/dev/null; PRC=$?
sed 's/^/  | /' "$W/b2.peer.log"
[ "$PRC" -eq 0 ] && [ -f "$DA" ] && [ ! -f "$FA" ] || _f "boot 2 badcert peer failed"
grade_badcert_boot "$W/b2.boot.log" || _f "boot 2 badcert check failed"

# ---- Boot 3: Part B 2-VM Noise KK SC-5 AI Cluster + Settings -> Cloud 11-locale SemiGui ----
echo "  --- boot 3: Part B 2-VM Noise KK :51823 + ZL-1 + Settings -> Cloud SemiGui 1024x768 ---"
PA="$W/b3-a.port"; PB="$W/b3-b.port"; RDY="$W/b3.ready"; STOP="$W/b3.stop"
$PY -u scripts/webmail-aicluster-peer.py --mode dual "$PA" "$PB" "$RDY" "$STOP" > "$W/b3.bridge.log" 2>&1 &
BR_PID=$!
for _ in $(seq 1 40); do [ -s "$PA" ] && [ -s "$PB" ] && break; sleep 0.1; done
WPA="$(cat "$PA" 2>/dev/null)"; WPB="$(cat "$PB" 2>/dev/null)"
[ -n "$WPA" ] && [ -n "$WPB" ] || { echo "b3 dual bridge failed"; exit 1; }
qemu-system-aarch64 -M virt -m 256M -display none -drive file="$W/nvme-a.img",if=none,format=raw,id=d0 -device nvme,serial=waia,drive=d0 \
    $FW_AI_A -netdev socket,id=n0,connect=127.0.0.1:"$WPA" -device virtio-net-device,netdev=n0 \
    -serial tcp:127.0.0.1:6528,server,nowait -qmp tcp:127.0.0.1:6529,server,nowait &
QPID_A=$!
qemu-system-aarch64 -M virt -m 256M -display none -vga none -device VGA,xres=1024,yres=768 \
    -drive file="$W/nvme-b.img",if=none,format=raw,id=d0 -device nvme,serial=waib,drive=d0 \
    $FW_AI_B -netdev socket,id=n0,connect=127.0.0.1:"$WPB" -device virtio-net-device,netdev=n0 \
    -serial tcp:127.0.0.1:6530,server,nowait -qmp tcp:127.0.0.1:6531,server,nowait &
QPID_B=$!
timeout 240 $PY - "$W" 6528 6530 "$W/b3-a.log" "$W/b3-b.log" << 'PYB3'
import importlib.util, os, sys, time
w, pa, pb, loga, logb = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4], sys.argv[5]
spec = importlib.util.spec_from_file_location("drv", f"{w}/drv.py"); h = importlib.util.module_from_spec(spec); spec.loader.exec_module(h)
sa = h.sd.connect_serial(pa, ceiling=120)
sb = h.sd.connect_serial(pb, ceiling=120)
ba, bb, acca, accb = bytearray(), bytearray(), bytearray(), bytearray()
def send_a(c, t=60):
    sa.sendall(c.encode() + b"\n"); out = h.drain_to(sa, ba, h.sd.PROMPT, t); acca.extend(out); return out
def send_b(c, t=60):
    sb.sendall(c.encode() + b"\n"); out = h.drain_to(sb, bb, h.sd.PROMPT, t); accb.extend(out); return out
try:
    acca.extend(h.drain_to(sa, ba, h.sd.PROMPT, 120))
    accb.extend(h.drain_to(sb, bb, h.sd.PROMPT, 120))
    for c in ["claimdisk nvme", "afriai seed", "afriai selftest", "afriwall enable"]:
        send_a(c)
        send_b(c)

    sb.sendall(b"afriai serve\n")
    h.wait_pat(sb, bb, accb, b"[afri-ai] listening :51823 Noise_KK worker_enabled=1", 45)
    dl_mac = time.time() + 10.0
    while time.time() < dl_mac and not os.path.exists(f"{w}/b3.ready.macs"):
        time.sleep(0.05)

    send_a("afriai ask 10.0.2.250 summarize africa trade", 90)
    send_a("afriai ask 10.0.2.250 --bad-digest bad", 60)
    send_a("afriai ask 10.0.2.250 --over-budget over", 60)
    send_a("afriai ask 10.0.2.248 unknown peer test", 30)
    h.wait_pat(sb, bb, accb, b"[afri-ai] job_ok ", 30)

    sb.sendall(b"\x03")
    accb.extend(h.drain_to(sb, bb, h.sd.PROMPT, 30))

    for c in ["gui", "desk cloud open", "desk cloud probe", "desk verify", "desk cloud status", "desk lang qps", "desk verify", "desk cloud close", "desk lang en", "desk lang check", "desk lang fit", "sync"]:
        send_b(c, 60)
    send_a("sync")
finally:
    open(loga, "wb").write(bytes(acca))
    open(logb, "wb").write(bytes(accb))
    sa.close(); sb.close()
PYB3
touch "$STOP"
kill "$QPID_A" "$QPID_B" "$BR_PID" 2>/dev/null; wait "$QPID_A" "$QPID_B" "$BR_PID" 2>/dev/null
QPID_A=""; QPID_B=""; BR_PID=""
grade_aicluster_vm "$W/b3-a.log" "$W/b3-b.log" || {
    echo "  === b3-a tail ==="; clean "$W/b3-a.log" | tail -40 | sed 's/^/  | /'
    echo "  === b3-b tail ==="; clean "$W/b3-b.log" | tail -40 | sed 's/^/  | /'
    _f "boot 3 2-VM AI cluster + UI failed"
}

# ---- Boot 4: Part B Peer Negative Controls (unpaired, bad digest, budget, disabled, corrupt .afriw) ----
echo "  --- boot 4: Part B peer negative controls (unpaired/disabled/corrupt .afriw) ---"
run_ai_neg() {
    local sub="$1" sp="$2" qp="$3" extra_cmd="$4" serve_cmd="$5"
    local P="$W/neg-$sub.port" G="$W/neg-$sub.go" D="$W/neg-$sub.done" F="$W/neg-$sub.fail"
    $PY -u scripts/webmail-aicluster-peer.py --mode ai-neg "$P" "$G" "$D" "$F" "$B_PK" "$A_SK" "$MODEL_SHA" "$sub" > "$W/neg-$sub.peer.log" 2>&1 &
    PEER_PID=$!
    for _ in $(seq 1 40); do [ -s "$P" ] && break; sleep 0.1; done
    local WP="$(cat "$P" 2>/dev/null)"
    [ -n "$WP" ] || { echo "ai-neg-$sub bind failed"; return 1; }
    qemu-system-aarch64 -M virt -m 256M -display none -drive file="$W/nvme-b.img",if=none,format=raw,id=d0 -device nvme,serial="neg$sub",drive=d0 \
        $FW_AI_B -netdev socket,id=n0,connect=127.0.0.1:"$WP" -device virtio-net-device,netdev=n0 \
        -serial tcp:127.0.0.1:"$sp",server,nowait -qmp tcp:127.0.0.1:"$qp",server,nowait &
    QPID=$!
    timeout 160 $PY - "$W" "$sp" "$G" "$D" "$F" "$extra_cmd" "$serve_cmd" > "$W/neg-$sub.boot.log" 2>&1 << 'PYNEG'
import importlib.util, os, socket, sys, time
w, sp, gofile, donefile, failfile, extra_cmd, serve_cmd = sys.argv[1], int(sys.argv[2]), sys.argv[3], sys.argv[4], sys.argv[5], sys.argv[6], sys.argv[7]
spec = importlib.util.spec_from_file_location("drv", f"{w}/drv.py"); h = importlib.util.module_from_spec(spec); spec.loader.exec_module(h)
s = h.sd.connect_serial(sp, ceiling=120)
buf, acc = bytearray(), bytearray()
try:
    h.drain_to(s, buf, h.sd.PROMPT, 120)
    for c in ["claimdisk nvme"] + ([extra_cmd] if extra_cmd else []):
        s.sendall(c.encode() + b"\n"); h.drain_to(s, buf, h.sd.PROMPT, 60)
    s.sendall(serve_cmd.encode() + b"\n")
    h.wait_pat(s, buf, acc, b"[afri-ai] listening :51823", 45)
    open(gofile, "w").write("go\n")
    dl = time.time() + 80
    while time.time() < dl:
        if os.path.exists(donefile) or os.path.exists(failfile): break
        s.settimeout(0.2)
        try:
            ch = s.recv(4096)
            if ch: buf.extend(ch); print(ch.decode(errors="replace"), end="", flush=True)
        except socket.timeout: pass
    s.sendall(b"\x03"); h.drain_to(s, buf, h.sd.PROMPT, 30)
finally:
    s.close()
PYNEG
    kill "$QPID" 2>/dev/null; wait "$QPID" 2>/dev/null; QPID=""
    wait "$PEER_PID" 2>/dev/null; local rc=$?; PEER_PID=""
    sed 's/^/  | /' "$W/neg-$sub.peer.log"
    [ "$rc" -eq 0 ] && [ -f "$D" ] && [ ! -f "$F" ]
}

run_ai_neg controls 6532 6533 "" "afriai serve" || _f "ai-neg controls failed"
run_ai_neg disabled 6534 6535 "" "afriai serve disabled" || _f "ai-neg disabled failed"
run_ai_neg corrupt  6532 6533 "afriai seed corrupt" "afriai serve" || _f "ai-neg corrupt .afriw failed"

rm -f "$W/nvme-a.img" "$W/nvme-b.img"
if [ "$fail" -eq 0 ]; then
    echo "PC WEBMAIL AICLUSTER TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC WEBMAIL AICLUSTER TEST FAILED"
exit 1
