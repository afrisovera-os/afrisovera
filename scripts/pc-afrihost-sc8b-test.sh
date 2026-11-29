#!/usr/bin/env bash
# pc-afrihost-sc8b: end-to-end Wave 13C Slice W13-3 (AfriHost SC-8b) verification on the PC kernel.
#
# Verifies:
#   - scripts/afrihost-sc8b-peer.py --selftest
#   - scripts/build-afrihost.sh reproducibility (cmp -s kernel/src/pc/afri-httpd-x86_64.bin) + zero rsa symbols
#   - Boot 0: 16 MiB NVMe formatted with AFRIVFS2 (v1())
#   - Boot 1 (NVMe + test-grants + test-sc8b-*):
#       * :80 ACME HTTP-01 (AcmeWrite provisioned) -> 200 OK; :80 GET / -> 301 HTTPS redirect
#       * :443 TLS 1.3 handshake + GET / -> 200 OK; TLS 1.2 downgrade refused
#       * readonly AcmeChallenge write refused E_PERM inside afri-httpd
#       * /drive/ traversal (../, %2e%2e), dotfiles, expired/forged/RO tokens -> 403
#       * <25% free-space floor -> 507 Insufficient Storage; DELETE fill.bin reclaims space
#       * 256 KiB PUT /drive/docs/hello.bin -> PROPFIND 207 -> GET 200 -> share-token GET 200
#       * Clean Ctrl+C exit: 0/0/0 sockets, frames0 == frames1, max tick gap <= 50,000 us
#   - Boot 2 (cold reboot persistence without re-seeding): 256 KiB hello.bin intact over TLS 1.3
#   - Boot 3 (unset CMOS clock -rtc base=2020-01-01T00:00:00): TLS 1.3 fails closed
#   - Boot 4 (vfs1-trial read-only): PUT/DELETE -> 403 while GET succeeds
#   - Boot 5 (unmounted v1 without test-grants): GET / & ACME -> 404 (fallback_scope_bytes gated)
set -u
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"

echo "== pc-afrihost-sc8b: TLS 1.3, ACME HTTP-01, afri-drive, & Pre-SC-8b release guard =="
$PY scripts/afrihost-sc8b-peer.py --selftest || { echo "PC AFRIHOST SC8B TEST FAILED (peer selftest)"; exit 1; }

W="$(mktemp -d "$T/pc-afrihost-sc8b.XXXXXX")"
if ! bash scripts/build-afrihost.sh "$W/bins"; then
    rm -rf "$W"
    echo "PC AFRIHOST SC8B TEST FAILED (build-afrihost)"
    exit 1
fi
for bin in afri-httpd-x86_64.bin afri-dns-x86_64.bin; do
    if ! cmp -s "$W/bins/$bin" "kernel/src/pc/$bin"; then
        echo "  FAIL: kernel/src/pc/$bin differs from freshly built $W/bins/$bin"
        rm -rf "$W"
        echo "PC AFRIHOST SC8B TEST FAILED (bin reproducibility)"
        exit 1
    fi
done

mkdir -p "$W/tls"
openssl genpkey -algorithm ED25519 -out "$W/tls/key.pem" 2>/dev/null
openssl pkcs8 -topk8 -nocrypt -in "$W/tls/key.pem" -outform DER -out "$W/tls/key.der" 2>/dev/null
openssl req -new -x509 -key "$W/tls/key.pem" -subj "/CN=afrisovera.local" \
    -addext "subjectAltName=DNS:afrisovera.local" -days 1460 -out "$W/tls/cert.pem" 2>/dev/null
openssl x509 -in "$W/tls/cert.pem" -outform DER -out "$W/tls/cert.der" 2>/dev/null
DRIVE_KEY_HEX="$($PY -c 'import os,sys; k=os.urandom(32); open(sys.argv[1],"wb").write(k); print(k.hex())' "$W/tls/drive.key")"
[ -s "$W/tls/cert.der" ] && [ -s "$W/tls/key.der" ] && [ -s "$W/tls/drive.key" ] || {
    rm -rf "$W"
    echo "PC AFRIHOST SC8B TEST FAILED (test key generation)"
    exit 1
}

BL="$(mktemp)"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
if [ ! -r "$PC_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    rm -f "$BL"
    rm -rf "$W"
    echo "PC AFRIHOST SC8B TEST FAILED (build mansa-pc)"
    exit 1
fi
rm -f "$BL"

export PC_CPU="${PC_CPU:-max}"
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"

IMG="$W/nvme.img"
head -c 16777216 /dev/zero > "$IMG"
NVME="-drive file=$IMG,if=none,format=raw,id=d0 -device nvme,serial=afrihost8b,drive=d0"
FW_SC8B="-fw_cfg name=opt/afrisovera/test-grants,string=1 -fw_cfg name=opt/afrisovera/test-sc8b-cert,file=$W/tls/cert.der -fw_cfg name=opt/afrisovera/test-sc8b-key,file=$W/tls/key.der -fw_cfg name=opt/afrisovera/test-sc8b-drivekey,file=$W/tls/drive.key"

clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//'; }

echo "  --- boot 0: format AFRIVFS2 on 16 MiB NVMe ---"
qemu-system-aarch64 -M virt -m 256M -display none $NVME \
    -serial "tcp:127.0.0.1:6380,server,nowait" -qmp "tcp:127.0.0.1:6381,server,nowait" &
QPID=$!
timeout 120 $PY -u scripts/lib/cell-keys.py 6380 6381 "$W" "claimdisk nvme" "vfsformat v1" > "$W/b0a.log" 2>&1
kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null
CODE="$(clean "$W/b0a.log" | sed -n 's/^vfsformat: to go ahead, type: vfsformat v1 yes \([0-9]*\)$/\1/p' | head -1)"
[ -n "$CODE" ] || { clean "$W/b0a.log" | tail -25; rm -rf "$W"; echo "PC AFRIHOST SC8B TEST FAILED (vfsformat code)"; exit 1; }
qemu-system-aarch64 -M virt -m 256M -display none $NVME \
    -serial "tcp:127.0.0.1:6380,server,nowait" -qmp "tcp:127.0.0.1:6381,server,nowait" &
QPID=$!
timeout 120 $PY -u scripts/lib/cell-keys.py 6380 6381 "$W" "vfsformat v1 yes $CODE" "sync" > "$W/b0b.log" 2>&1
kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null

run_leg() {
    local name="$1" sport="$2" qport="$3" extra_qemu="$4" seed_cmds="$5" mode="$6" peer_extra="$7" need_443="$8" need_53="${9:-1}"
    local PFILE="$W/$name.port" GFILE="$W/$name.go" DFILE="$W/$name.done" FFILE="$W/$name.fail" PLOG="$W/$name.peer.log" SLOG="$W/$name.boot.log"
    $PY -u scripts/afrihost-sc8b-peer.py --mode "$mode" "$PFILE" "$GFILE" "$DFILE" "$FFILE" $peer_extra > "$PLOG" 2>&1 &
    local PEER_PID=$!
    for _ in $(seq 1 40); do [ -s "$PFILE" ] && break; sleep 0.1; done
    local WPORT="$(cat "$PFILE" 2> /dev/null)"
    [ -n "$WPORT" ] || { kill "$PEER_PID" 2> /dev/null; echo "peer never bound port ($name)"; return 1; }
    eval "qemu-system-aarch64 -M virt -m 256M -display none $extra_qemu -netdev socket,id=n0,connect=127.0.0.1:$WPORT -device virtio-net-device,netdev=n0 -serial tcp:127.0.0.1:$sport,server,nowait -qmp tcp:127.0.0.1:$qport,server,nowait &"
    local QPID=$!
    timeout 210 $PY - "$sport" "$GFILE" "$DFILE" "$FFILE" "$seed_cmds" "$need_443" "$need_53" > "$SLOG" 2>&1 << 'PYDRV'
import importlib.util, os, socket, sys, time
sport, gofile, donefile, failfile, seed_cmds = int(sys.argv[1]), sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5]
need_443, need_53 = sys.argv[6] == "1", sys.argv[7] == "1"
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
for cmd in [c for c in seed_cmds.split(";") if c]:
    s.sendall(cmd.encode() + b"\n")
    out = drain_to(s, buf, sd.PROMPT, timeout=60)
    print(out.decode(errors="replace"), end="", flush=True)
s.sendall(b"afrihost\n")
acc = bytearray()
deadline = time.time() + 45
if need_53:
    r80, r443, r53 = False, not need_443, False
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
        if b"[afri-httpd] listening :80" in acc: r80 = True
        if b"[afri-httpd] listening :443 TLS 1.3" in acc: r443 = True
        if b"[afri-dns] listening udp:53" in acc: r53 = True
        if r80 and r443 and r53: break
    if not (r80 and r443 and r53):
        raise RuntimeError(f"daemons not ready r80={r80} r443={r443} r53={r53}")
else:
    # Without test-grants, grant_private suppresses afri-httpd's private COM1 prints;
    # wait for kernel-logged [P1] exit 3 from afri-dns and give afri-httpd 1 s to bind :80.
    while time.time() < deadline:
        left = deadline - time.time()
        s.settimeout(max(0.1, left))
        try:
            chunk = s.recv(4096)
        except socket.timeout:
            break
        if not chunk:
            break
        acc.extend(chunk)
        print(chunk.decode(errors="replace"), end="", flush=True)
        if b"[P1] exit 3" in acc:
            break
    if b"[P1] exit 3" not in acc:
        raise RuntimeError("boot 5 afri-dns exit 3 missing")
    time.sleep(1.5)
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

echo "  --- boot 1: SC-8b TLS 1.3 + ACME HTTP-01 + afri-drive + 507 + failing controls ---"
run_leg b1 6382 6383 "$NVME $FW_SC8B" "afrihostseed sc8b;afrihostseed fill75" main "$W/tls/cert.pem $DRIVE_KEY_HEX" 1 || _f "boot 1 main matrix"
S1="$(clean "$W/b1.boot.log")"
grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$S1" && _f "boot 1 kernel panicked"
grep -aq '\[afri-httpd\] outbound dial refused E_PERM' <<< "$S1" || _f "boot 1 missing outbound dial E_PERM"
grep -aq '\[afri-httpd\] readonly scope write refused E_PERM' <<< "$S1" || _f "boot 1 missing readonly scope write E_PERM"
grep -aq '\[afri-httpd\] exit 0' <<< "$S1" || _f "boot 1 afri-httpd exit 0 missing"
grep -aqE '^\[afrihost\] 2 ended; sockets open 0/0/0; frames in use ([0-9]+) before and \1 after \(ok\)$' <<< "$S1" || _f "boot 1 socket/frame leak"
GAP="$(grep -aoE '^\[afrihost\] max tick gap: [0-9]+ us$' <<< "$S1" | grep -oE '[0-9]+' | head -1)"
[ -n "$GAP" ] && [ "$GAP" -le 50000 ] || _f "boot 1 tick gap ${GAP:-missing} > 50000 us"

echo "  --- boot 2: cold reboot CoW persistence check ---"
run_leg b2 6384 6385 "$NVME $FW_SC8B" "" persist "$W/tls/cert.pem $DRIVE_KEY_HEX" 1 || _f "boot 2 cold reboot persistence"

echo "  --- boot 3: unset CMOS clock (-rtc base=2020-01-01T00:00:00) fails closed ---"
run_leg b3 6386 6387 "$NVME $FW_SC8B -rtc base=2020-01-01T00:00:00" "" unsetclock "$W/tls/cert.pem $DRIVE_KEY_HEX" 1 || _f "boot 3 unset clock refusal"
S3="$(clean "$W/b3.boot.log")"
grep -aq '\[afri-httpd\] tls refused: clock unset' <<< "$S3" || _f "boot 3 missing clock unset log"

echo "  --- boot 4: vfs1-trial read-only refuses PUT/DELETE 403 ---"
run_leg b4 6388 6389 "$NVME $FW_SC8B -fw_cfg name=opt/afrisovera/vfs1-trial,string=1" "" trial "$W/tls/cert.pem $DRIVE_KEY_HEX" 1 || _f "boot 4 trial RO check"

echo "  --- boot 5: unmounted v1 without test-grants refuses fallback_scope_bytes (404) ---"
run_leg b5 6390 6391 "" "" unmounted "" 0 0 || _f "boot 5 unmounted fallback gate"
S5="$(clean "$W/b5.boot.log")"
grep -aq '\[afri-dns\] zone load failed' <<< "$S5" || _f "boot 5 afri-dns zone refusal missing"
grep -aq '\[P0\] exit 0' <<< "$S5" || _f "boot 5 P0 exit 0 missing"
grep -aqE '^\[afrihost\] 2 ended; sockets open 0/0/0;' <<< "$S5" || _f "boot 5 socket leak"
grep -aq '\[afri-httpd\] listening :80' <<< "$S5" && _f "boot 5 private console leaked to COM1 without test-grants"

rm -f "$IMG"
if [ "$fail" -eq 0 ]; then
    rm -rf "$W"
    echo "PC AFRIHOST SC8B TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC AFRIHOST SC8B TEST FAILED"
exit 1
