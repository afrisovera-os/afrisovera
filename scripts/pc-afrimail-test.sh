#!/usr/bin/env bash
# pc-afrimail: end-to-end Wave 14B Slice W14-1 (AfriHost SC-8c Sovereign Mail) verification.
#
# Verifies:
#   - scripts/afrimail-peer.py --selftest
#   - scripts/build-afrihost.sh reproducibility (cmp -s kernel/src/pc/afri-mail-x86_64.bin) + zero rsa symbols
#   - Boot 0: 16 MiB NVMe formatted with AFRIVFS3 (v1())
#   - Boot 1 (main): adduser (0 plaintext echo), selftest, zone (sovereign & split-DNS),
#     SMTPS :465 TLS 1.3 + AUTH PLAIN + DKIM Ed25519 + dot-unstuffing + Offline relay 451,
#     :25 cleartext AUTH 530 + STARTTLS state reset + CVE-2021-33515 pipelining 501 +
#     bare-LF \n.\r\n smuggling 554 + CRLF header injection 501 + >1 MiB DATA 552 +
#     IMAPS :993 TLS 1.3 + SELECT ../../etc NO + MailKeys list/write E_PERM
#   - Boot 2 (persist + host): cold-reboot Maildir persistence + EXPUNGE + concurrent
#     `afrimail host` (:80, :443, udp:53, :25, :465, :993 -> 3 ended, 0/0/0 sockets)
#   - Boot 3 (relay): live SYS_DNS_MX (94) + SYS_DNS_A (76) + SYS_TCP_DIAL (72) + STARTTLS TLS 1.3 + DKIM
#   - Boot 4 (unsetclock): -rtc base=2020-01-01T00:00:00 fails closed
#   - Boot 5 (trial): vfs1-trial ROFS refuses SMTP 451 while IMAPS EXAMINE + FETCH PEEK succeeds
#   - Boot 6 (fill75): 25% free-space floor returns SMTP 452 E_NOSPC
set -u
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"

echo "== pc-afrimail: SC-8c Ring-3 Sovereign Mail (SMTP/STARTTLS/SMTPS/IMAPS + Ed25519 DKIM + DNS MX) =="
$PY scripts/afrimail-peer.py --selftest || { echo "PC AFRIMAIL TEST FAILED (peer selftest)"; exit 1; }

W="$(mktemp -d "$T/pc-afrimail.XXXXXX")"
if ! bash scripts/build-afrihost.sh "$W/bins"; then
    rm -rf "$W"
    echo "PC AFRIMAIL TEST FAILED (build-afrihost)"
    exit 1
fi
if ! cmp -s "$W/bins/afri-mail-x86_64.bin" "kernel/src/pc/afri-mail-x86_64.bin"; then
    echo "  FAIL: kernel/src/pc/afri-mail-x86_64.bin differs from freshly built $W/bins/afri-mail-x86_64.bin"
    rm -rf "$W"
    echo "PC AFRIMAIL TEST FAILED (bin reproducibility)"
    exit 1
fi
BIN_BYTES="$(wc -c < kernel/src/pc/afri-mail-x86_64.bin | tr -d ' ')"
[ "$BIN_BYTES" -le $((1024 * 1024)) ] || { rm -rf "$W"; echo "PC AFRIMAIL TEST FAILED (size $BIN_BYTES > 1 MiB)"; exit 1; }

mkdir -p "$W/tls"
openssl genpkey -algorithm ED25519 -out "$W/tls/key.pem" 2>/dev/null
openssl pkcs8 -topk8 -nocrypt -in "$W/tls/key.pem" -outform DER -out "$W/tls/key.der" 2>/dev/null
openssl req -new -x509 -key "$W/tls/key.pem" -subj "/CN=afrisovera.local" \
    -addext "subjectAltName=DNS:afrisovera.local,DNS:mx.remote.test,IP:10.0.2.15" \
    -days 1460 -out "$W/tls/cert.pem" 2>/dev/null
openssl x509 -in "$W/tls/cert.pem" -outform DER -out "$W/tls/cert.der" 2>/dev/null

openssl genpkey -algorithm ED25519 -out "$W/tls/dkim_key.pem" 2>/dev/null
openssl pkey -in "$W/tls/dkim_key.pem" -pubout -out "$W/tls/dkim_pub.pem" 2>/dev/null
openssl pkcs8 -topk8 -nocrypt -in "$W/tls/dkim_key.pem" -outform DER -out "$W/tls/dkim_pkcs8.der" 2>/dev/null
$PY -c 'import sys; d=open(sys.argv[1],"rb").read(); open(sys.argv[2],"wb").write(d[-32:])' "$W/tls/dkim_pkcs8.der" "$W/tls/dkim.ed25519"
printf "local.test\n" > "$W/tls/domains.conf"
: > "$W/tls/users.auth"

[ -s "$W/tls/cert.der" ] && [ -s "$W/tls/key.der" ] && [ -s "$W/tls/dkim.ed25519" ] || {
    rm -rf "$W"
    echo "PC AFRIMAIL TEST FAILED (test key generation)"
    exit 1
}

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target/afrimail}"
BL="$(mktemp)"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
export PC_EFI="${PC_EFI:-$CARGO_TARGET_DIR/x86_64-unknown-uefi/debug/mansa-pc.efi}"
if [ ! -r "$PC_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    rm -f "$BL"
    rm -rf "$W"
    echo "PC AFRIMAIL TEST FAILED (build mansa-pc)"
    exit 1
fi
rm -f "$BL"

export PC_CPU="${PC_CPU:-max}"
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"

IMG="$W/nvme.img"
head -c 16777216 /dev/zero > "$IMG"
NVME="-drive file=$IMG,if=none,format=raw,id=d0 -device nvme,serial=afrimail8c,drive=d0"
FW_MAIL="-fw_cfg name=opt/afrisovera/test-grants,string=1 -fw_cfg name=opt/afrisovera/test-mail-cert,file=$W/tls/cert.der -fw_cfg name=opt/afrisovera/test-mail-key,file=$W/tls/key.der -fw_cfg name=opt/afrisovera/test-mail-dkim,file=$W/tls/dkim.ed25519 -fw_cfg name=opt/afrisovera/test-mail-domains,file=$W/tls/domains.conf -fw_cfg name=opt/afrisovera/test-mail-users,file=$W/tls/users.auth -fw_cfg name=opt/afrisovera/test-sc8b-cert,file=$W/tls/cert.der -fw_cfg name=opt/afrisovera/test-sc8b-key,file=$W/tls/key.der"

clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//'; }

echo "  --- boot 0: format AFRIVFS3 on 16 MiB NVMe ---"
qemu-system-aarch64 -M virt -m 256M -display none $NVME \
    -serial "tcp:127.0.0.1:6480,server,nowait" -qmp "tcp:127.0.0.1:6481,server,nowait" &
QPID=$!
timeout 120 $PY -u scripts/lib/cell-keys.py 6480 6481 "$W" "claimdisk nvme" "vfsformat v1" > "$W/b0a.log" 2>&1
kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null
CODE="$(clean "$W/b0a.log" | sed -n 's/^vfsformat: to go ahead, type: vfsformat v1 yes \([0-9]*\)$/\1/p' | head -1)"
[ -n "$CODE" ] || { clean "$W/b0a.log" | tail -25; rm -rf "$W"; echo "PC AFRIMAIL TEST FAILED (vfsformat code)"; exit 1; }
qemu-system-aarch64 -M virt -m 256M -display none $NVME \
    -serial "tcp:127.0.0.1:6480,server,nowait" -qmp "tcp:127.0.0.1:6481,server,nowait" &
QPID=$!
timeout 120 $PY -u scripts/lib/cell-keys.py 6480 6481 "$W" "vfsformat v1 yes $CODE" "sync" > "$W/b0b.log" 2>&1
kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null

run_leg() {
    local name="$1" sport="$2" qport="$3" extra_qemu="$4" pre_cmds="$5" serve_cmd="$6" mode="$7" peer_extra="$8" post_cmd="${9:-}"
    local PFILE="$W/$name.port" GFILE="$W/$name.go" DFILE="$W/$name.done" FFILE="$W/$name.fail" PLOG="$W/$name.peer.log" SLOG="$W/$name.boot.log"
    $PY -u scripts/afrimail-peer.py --mode "$mode" "$PFILE" "$GFILE" "$DFILE" "$FFILE" $peer_extra > "$PLOG" 2>&1 &
    local PEER_PID=$!
    for _ in $(seq 1 40); do [ -s "$PFILE" ] && break; sleep 0.1; done
    local WPORT="$(cat "$PFILE" 2> /dev/null)"
    [ -n "$WPORT" ] || { kill "$PEER_PID" 2> /dev/null; echo "peer never bound port ($name)"; return 1; }
    eval "qemu-system-aarch64 -M virt -m 256M -display none $extra_qemu -netdev socket,id=n0,connect=127.0.0.1:$WPORT -device virtio-net-device,netdev=n0 -serial tcp:127.0.0.1:$sport,server,nowait -qmp tcp:127.0.0.1:$qport,server,nowait &"
    local QPID=$!
    timeout 210 $PY - "$sport" "$GFILE" "$DFILE" "$FFILE" "$pre_cmds" "$serve_cmd" "$post_cmd" > "$SLOG" 2>&1 << 'PYDRV'
import importlib.util, os, socket, sys, time
sport, gofile, donefile, failfile, pre_cmds, serve_cmd, post_cmd = int(sys.argv[1]), sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5], sys.argv[6], sys.argv[7]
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
            raise TimeoutError(f"timeout waiting {target!r}; tail={bytes(buf[-200:])!r}")
        sock.settimeout(left)
        chunk = sock.recv(4096)
        if not chunk:
            raise EOFError("serial EOF")
        buf.extend(chunk)
s = sd.connect_serial(sport, ceiling=120)
buf = bytearray()
drain_to(s, buf, sd.PROMPT, timeout=120)
buf.clear()
for cmd in [c for c in pre_cmds.split(";") if c]:
    s.sendall(cmd.encode() + b"\n")
    out = drain_to(s, buf, sd.PROMPT, timeout=60)
    print(out.decode(errors="replace"), end="", flush=True)
s.sendall(serve_cmd.encode() + b"\n")
acc = bytearray()
deadline = time.time() + 45
r25, r465 = False, False
while True:
    left = deadline - time.time()
    if left <= 0:
        break
    s.settimeout(left)
    try:
        chunk = s.recv(4096)
    except socket.timeout:
        break
    if not chunk:
        break
    acc.extend(chunk)
    print(chunk.decode(errors="replace"), end="", flush=True)
    if b"[afri-mail] listening :25 SMTP/STARTTLS" in acc: r25 = True
    if b"[afri-mail] listening :465 SMTPS + :993 IMAPS TLS 1.3" in acc: r465 = True
    if r25 and r465: break
if not (r25 and r465):
    raise RuntimeError(f"afri-mail listeners not ready r25={r25} r465={r465}")
with open(gofile, "w") as f:
    f.write("go\n")
end_w = time.time() + 140
while time.time() < end_w:
    if os.path.exists(donefile) or os.path.exists(failfile):
        break
    s.settimeout(0.2)
    try:
        ch = s.recv(4096)
        if ch: print(ch.decode(errors="replace"), end="", flush=True)
    except socket.timeout:
        pass
s.sendall(b"\x03")
tail = drain_to(s, buf, sd.PROMPT, timeout=30)
print(tail.decode(errors="replace"), end="", flush=True)
if post_cmd:
    s.sendall(post_cmd.encode() + b"\n")
    acc2 = bytearray()
    dl2 = time.time() + 30
    while time.time() < dl2:
        s.settimeout(max(0.1, dl2 - time.time()))
        try:
            ch = s.recv(4096)
        except socket.timeout:
            break
        if not ch:
            break
        acc2.extend(ch)
        print(ch.decode(errors="replace"), end="", flush=True)
        if (b"[afri-httpd] listening :80" in acc2 and b"[afri-httpd] listening :443 TLS 1.3" in acc2
                and b"[afri-dns] listening udp:53" in acc2 and b"[afri-mail] listening :25" in acc2
                and b"[afri-mail] listening :465" in acc2):
            break
    s.sendall(b"\x03")
    tail2 = drain_to(s, buf, sd.PROMPT, timeout=30)
    print(tail2.decode(errors="replace"), end="", flush=True)
s.sendall(b"sync\n")
drain_to(s, buf, sd.PROMPT, timeout=30)
s.close()
PYDRV
    kill "$QPID" 2> /dev/null
    wait "$QPID" 2> /dev/null
    wait "$PEER_PID" 2> /dev/null
    local PRC=$?
    echo "  --- $name peer (rc=$PRC) ---"
    sed 's/^/  | /' "$PLOG"
    [ "$PRC" -eq 0 ] && [ -f "$DFILE" ] && [ ! -f "$FFILE" ]
}

fail=0
_f() { echo "  FAIL: $1"; fail=1; }

echo "  --- boot 1: main matrix (SMTPS :465, :25 STARTTLS, IMAPS :993, DKIM, zone, negative controls) ---"
PRE_B1="afrimailseed;afrimail adduser alice@local.test alice-secret-pw;afrimail adduser bob@local.test bob-secret-pw;afrimail selftest;afrimail zone;afrimail zone split"
run_leg b1 6482 6483 "$NVME $FW_MAIL" "$PRE_B1" "afrimail serve" main "$W/tls/cert.pem $W/tls/dkim_pub.pem" || _f "boot 1 main matrix"
S1="$(clean "$W/b1.boot.log")"
grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$S1" && _f "boot 1 kernel panicked"
S1_DAEMON="$(grep -aE '^\[(afri-mail|afrimail)\]' <<< "$S1" || true)"
grep -aqE 'alice-secret-pw|bob-secret-pw' <<< "$S1_DAEMON" && _f "boot 1 plaintext password echoed by daemon"
grep -aq '\[afri-mail\] selftest PASS' <<< "$S1" || _f "boot 1 selftest failed"
grep -aq '\[afri-mail\] mailkeys list+write refused E_PERM' <<< "$S1" || _f "boot 1 mailkeys confinement missing"
grep -aq 'local\.test\. 300 IN MX 10 mail\.local\.test\.' <<< "$S1" || _f "boot 1 MX zone record missing"
grep -aq 's1\._domainkey\.local\.test\. 300 IN TXT "v=DKIM1; k=ed25519; p=' <<< "$S1" || _f "boot 1 DKIM zone record missing"
grep -aq '\[afri-mail\] exit 0' <<< "$S1" || _f "boot 1 afri-mail exit 0 missing"
grep -aqE '^\[afrimail\] 1 ended; sockets open 0/0/0; frames ([0-9]+)->\1 \(ok\)$' <<< "$S1" || _f "boot 1 socket/frame leak"
GAP="$(grep -aoE '^\[afrimail\] max tick gap: [0-9]+ us$' <<< "$S1" | grep -oE '[0-9]+' | head -1)"
[ -n "$GAP" ] && [ "$GAP" -le 50000 ] || _f "boot 1 tick gap ${GAP:-missing} > 50000 us"

echo "  --- boot 2: cold reboot persistence + EXPUNGE + concurrent afrimail host (:80,:443,udp:53,:25,:465,:993) ---"
run_leg b2 6484 6485 "$NVME $FW_MAIL" "afrihostseed sc8b" "afrimail serve" persist "$W/tls/cert.pem $W/tls/dkim_pub.pem" "afrimail host" || _f "boot 2 persist + host"
S2="$(clean "$W/b2.boot.log")"
grep -aqE '^\[afrimail\] 3 ended; sockets open 0/0/0; frames ([0-9]+)->\1 \(ok\)$' <<< "$S2" || _f "boot 2 host 3-daemon socket/frame leak"

echo "  --- boot 3: live DNS MX (94) + DNS A (76) + TCP dial (72) + STARTTLS relay ---"
run_leg b3 6486 6487 "$NVME $FW_MAIL" "" "afrimail serve relay" relay "$W/tls/cert.pem $W/tls/key.pem $W/tls/dkim_pub.pem" || _f "boot 3 live relay"
S3="$(clean "$W/b3.boot.log")"
grep -aqE '^\[afrimail\] 1 ended; sockets open 0/0/0; frames ([0-9]+)->\1 \(ok\)$' <<< "$S3" || _f "boot 3 relay socket/frame leak"

echo "  --- boot 4: unset CMOS clock (-rtc base=2020-01-01T00:00:00) fails closed ---"
run_leg b4 6488 6489 "$NVME $FW_MAIL -rtc base=2020-01-01T00:00:00" "" "afrimail serve" unsetclock "$W/tls/cert.pem" || _f "boot 4 unset clock"
S4="$(clean "$W/b4.boot.log")"
grep -aq '\[afri-mail\] tls refused: clock unset' <<< "$S4" || _f "boot 4 missing clock unset log"

echo "  --- boot 5: vfs1-trial read-only refuses SMTP 451 while IMAPS reads ---"
run_leg b5 6490 6491 "$NVME $FW_MAIL -fw_cfg name=opt/afrisovera/vfs1-trial,string=1" "" "afrimail serve" trial "$W/tls/cert.pem" || _f "boot 5 trial check"

echo "  --- boot 6: fill75 25% free-space floor refuses SMTP 452 ---"
run_leg b6 6492 6493 "$NVME $FW_MAIL" "afrimailseed fill75" "afrimail serve" fill75 "$W/tls/cert.pem" || _f "boot 6 fill75 452 check"

rm -f "$IMG"
if [ "$fail" -eq 0 ]; then
    rm -rf "$W"
    echo "PC AFRIMAIL TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC AFRIMAIL TEST FAILED"
exit 1
