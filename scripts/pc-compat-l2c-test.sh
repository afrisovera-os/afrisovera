#!/usr/bin/env bash
# pc-compat-l2c: Wave 14C Slice W14-3 end-to-end verification on the PC kernel.
#
# Verifies:
#   - scripts/pc-compat-l2c-peer.py --selftest
#   - scripts/build-afrihost.sh reproducibility (cmp -s kernel/src/pc/afri-httpd-x86_64.bin)
#   - musl 1.2.5 + Lua 5.4.7 shared liblua.so + dynamic cgi_host + daraja-linux.bin <= 65536 B
#   - Boot 0: 16 MiB NVMe formatted with AFRIVFS2 (v1())
#   - Boot 1 (NVMe + test-grants + sc8b TLS + L2c cells):
#       * Keep-alive TLS 1.3 GET/POST/HEAD/404/escape-EACCES/GET over /app/<cell>
#       * >= 12 back-to-back HTTPS /app/hello requests proving N=8 slot/KSTACK/VMO/frame reclamation
#       * /work/counter.txt (O_CREAT|O_WRONLY|O_APPEND), mkdirat, renameat2, fsync
#       * Confined guest access: /etc/afrihost/tls/key.der, /system/secret, /daraja/argv -> -EACCES (-13)
#       * Hardlink/symlink -> -EPERM (-1)
#       * Bounded .nia WASM cell -> 200 NIA_GATE_OK
#       * 5s infinite-loop CGI watchdog -> 504 Gateway Timeout, post-timeout /app/hello -> 200
#       * Clean Ctrl+C exit: 0/0/0 sockets, frames0 == frames1
#   - Boot 2 (cold reboot persistence without re-seeding): counter=14 intact on afrifs V3
#   - Boot 3 (vfs1-trial read-only): /work write refused -EROFS while read succeeds
set -uo pipefail
cd "$(dirname "$0")/.."
ROOT="$PWD"
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"; command -v python3 > /dev/null || PY=python
fail() { echo "  FAIL: $*"; echo "PC COMPAT L2C TEST FAILED"; exit 1; }

MUSL_VER=1.2.5
MUSL_URL="https://musl.libc.org/releases/musl-$MUSL_VER.tar.gz"
MUSL_SHA256="a9a118bbe84d8764da0ea0d28b3ab3fae8477fc7e4085d90102b8596fc7c75e4"
LUA_VER=5.4.7
LUA_URL="https://www.lua.org/ftp/lua-$LUA_VER.tar.gz"
LUA_SHA256="9fbf5e28ef86c69858f6d3d34eccc32e911c1a28b4120ff3e84aaa70cfbf1e30"

echo "== pc-compat-l2c: Daraja L2c AppWork + AfriGate /app/<cell> over TLS 1.3 =="
$PY scripts/pc-compat-l2c-peer.py --selftest || fail "peer selftest"

W="$(mktemp -d "$T/pc-compat-l2c.XXXXXX")"
mkdir -p "$W/bins" "$W/ref" "$W/so" "$W/cells" "$W/tls"

echo "  --- 1. afri-httpd reproducibility check ---"
bash scripts/build-afrihost.sh "$W/bins" || { rm -rf "$W"; fail "build-afrihost"; }
cmp -s "$W/bins/afri-httpd-x86_64.bin" "kernel/src/pc/afri-httpd-x86_64.bin" \
    || { rm -rf "$W"; fail "kernel/src/pc/afri-httpd-x86_64.bin differs from freshly built binary"; }

echo "  --- 2. musl $MUSL_VER + liblua.so ($LUA_VER) + dynamic cgi_host ---"
curl -fsSL --retry 3 -o "$W/musl.tgz" "$MUSL_URL" || { rm -rf "$W"; fail "fetch musl"; }
[ "$(sha256sum "$W/musl.tgz" | cut -d' ' -f1)" = "$MUSL_SHA256" ] || { rm -rf "$W"; fail "musl sha256 mismatch"; }
tar -xzf "$W/musl.tgz" -C "$W" || fail "unpack musl"
( cd "$W/musl-$MUSL_VER" && ./configure --prefix="$W/musl" > "$W/musl-cfg.log" 2>&1 \
    && make -j"$(nproc)" > "$W/musl-build.log" 2>&1 && make install > /dev/null 2>&1 ) \
    || { tail -25 "$W/musl-cfg.log" "$W/musl-build.log"; rm -rf "$W"; fail "musl build"; }
CC="$W/musl/bin/musl-gcc"
LD_MUSL="$W/musl/lib/libc.so"

curl -fsSL --retry 3 -o "$W/lua.tgz" "$LUA_URL" || { rm -rf "$W"; fail "fetch lua"; }
[ "$(sha256sum "$W/lua.tgz" | cut -d' ' -f1)" = "$LUA_SHA256" ] || { rm -rf "$W"; fail "lua sha256 mismatch"; }
tar -xzf "$W/lua.tgz" -C "$W" || fail "unpack lua"
mkdir -p "$W/luao"
for c in "$W/lua-$LUA_VER"/src/*.c; do
    case "$(basename "$c")" in lua.c|luac.c) continue ;; esac
    "$CC" -fPIC -std=gnu99 -O2 -DLUA_USE_POSIX -c "$c" -o "$W/luao/$(basename "${c%.c}").o" 2> "$W/lua-cc.log" \
        || { cat "$W/lua-cc.log"; rm -rf "$W"; fail "lua compile $(basename "$c")"; }
done
"$CC" -shared -Wl,-soname,liblua.so -Wl,-z,separate-code,-z,relro,-z,now \
    -o "$W/so/liblua.so" "$W"/luao/*.o -lm 2> "$W/liblua.log" || { cat "$W/liblua.log"; rm -rf "$W"; fail "liblua.so"; }
"$CC" -pie -fPIE -std=gnu99 -O2 -I"$W/lua-$LUA_VER/src" -Wl,-z,separate-code,-z,relro,-z,now \
    -Wl,--dynamic-linker,/lib/ld-musl-x86_64.so.1 \
    "tests/compat/l2c/cgi_host.c" -Wl,-rpath-link,"$W/so" -L"$W/so" -llua -lm -o "$W/ref/cgi_host" 2> "$W/cgihost.log" \
    || { cat "$W/cgihost.log"; rm -rf "$W"; fail "cgi_host build"; }
grep -q 'liblua\.so' <<< "$(readelf -d "$W/ref/cgi_host")" || { rm -rf "$W"; fail "cgi_host missing DT_NEEDED liblua.so"; }
cp "$LD_MUSL" "$W/so/ld-musl-x86_64.so.1"
strip --strip-debug "$W/so/ld-musl-x86_64.so.1" 2>/dev/null || true
strip --strip-unneeded "$W/so/liblua.so" "$W/ref/cgi_host" 2>/dev/null || true

echo "  --- 3. pack L2c cell bundles + niacell WASM ---"
"$PY" - "$W/ref/cgi_host" "$W/so/liblua.so" "$W/so/ld-musl-x86_64.so.1" "$W/cells" << 'EOF' || fail "pack l2c cells"
import os, sys

cgi_path, liblua_path, ld_path, out = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
cgi_b = open(cgi_path, "rb").read()
liblua_b = open(liblua_path, "rb").read()
ld_b = open(ld_path, "rb").read()
MTIME = 1768478400
next_ino = [1]

def entry(buf, name, mode, data):
    ino = next_ino[0] if name != "TRAILER!!!" else 0
    if name != "TRAILER!!!":
        next_ino[0] += 1
    n = name.encode() + b"\0"
    h = "070701" + "".join("%08x" % v for v in (ino, mode, 0, 0, 1, MTIME if name != "TRAILER!!!" else 0, len(data), 0, 0, 0, 0, len(n), 0))
    buf += h.encode() + n
    buf += b"\0" * (-len(buf) % 4)
    buf += data
    buf += b"\0" * (-len(buf) % 4)

def make_cell(cname, script_path, lua_src):
    buf = bytearray()
    entry(buf, "daraja", 0o040755, b"")
    entry(buf, "daraja/argv", 0o100644, b"cgi_host\0" + script_path.encode() + b"\0")
    entry(buf, "cgi_host", 0o100755, cgi_b)
    entry(buf, "lib", 0o040755, b"")
    entry(buf, "lib/ld-musl-x86_64.so.1", 0o100755, ld_b)
    entry(buf, "lib/liblua.so", 0o100755, liblua_b)
    entry(buf, "data", 0o040755, b"")
    entry(buf, script_path, 0o100644, open(lua_src, "rb").read())
    entry(buf, "TRAILER!!!", 0, b"")
    open(os.path.join(out, cname + ".cpio"), "wb").write(buf)
    print(f"  {cname}.cpio: {len(buf)} bytes")

make_cell("hello", "data/hello.lua", "tests/compat/l2c/hello.lua")
make_cell("escape", "data/escape.lua", "tests/compat/l2c/escape.lua")
make_cell("loop", "data/loop.lua", "tests/compat/l2c/loop.lua")

# Build tiny WASM v1 niacell module emitting "Status: 200\r\nContent-Type: text/plain\r\n\r\nNIA_GATE_OK\n"
def uleb(n):
    res = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            res.append(b | 0x80)
        else:
            res.append(b)
            return bytes(res)

def sleb(n):
    res = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if (n == 0 and (b & 0x40) == 0) or (n == -1 and (b & 0x40) != 0):
            res.append(b)
            return bytes(res)
        res.append(b | 0x80)

def sec(sid, payload):
    return bytes([sid]) + uleb(len(payload)) + payload

def name(s):
    b = s.encode()
    return uleb(len(b)) + b

t_sec = sec(1, uleb(2) + b"\x60\x01\x7f\x00" + b"\x60\x00\x00")
i_sec = sec(2, uleb(1) + name("env") + name("putc") + b"\x00" + uleb(0))
f_sec = sec(3, uleb(1) + uleb(1))
e_sec = sec(7, uleb(1) + name("run") + b"\x00" + uleb(1))
msg = b"Status: 200\r\nContent-Type: text/plain\r\n\r\nNIA_GATE_OK\n"
body = bytearray(uleb(0))
for ch in msg:
    body += b"\x41" + sleb(ch) + b"\x10" + uleb(0)
body.append(0x0B)
c_sec = sec(10, uleb(1) + uleb(len(body)) + bytes(body))
wasm = b"\x00asm\x01\x00\x00\x00" + t_sec + i_sec + f_sec + e_sec + c_sec
open(os.path.join(out, "niacell.nia"), "wb").write(wasm)
print(f"  niacell.nia: {len(wasm)} bytes")
EOF

echo "  --- 4. daraja-linux bridge (<= 65536 B) + mansa-pc kernel ---"
rustup target add x86_64-unknown-none > /dev/null 2>&1 || true
BRIDGE_TARGET="$W/bridge-target"
CARGO_TARGET_DIR="$BRIDGE_TARGET" RUSTFLAGS="-C link-arg=--apply-dynamic-relocs" cargo build --release \
    --manifest-path userland/daraja-linux/Cargo.toml --target x86_64-unknown-none --bin daraja-linux > "$W/bridge.log" 2>&1 \
    || { grep -E -A12 '^error' "$W/bridge.log" | head -60; rm -rf "$W"; fail "daraja-linux build"; }
OC="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/llvm-objcopy"
[ -x "$OC" ] || OC="$OC.exe"
"$OC" -O binary "$BRIDGE_TARGET/x86_64-unknown-none/release/daraja-linux" "$W/daraja-linux.bin" \
    || { rm -rf "$W"; fail "llvm-objcopy"; }
bsize=$(stat -c %s "$W/daraja-linux.bin")
echo "  daraja-linux.bin: $bsize bytes"
[ "$bsize" -le 65536 ] || { rm -rf "$W"; fail "daraja-linux.bin is $bsize bytes (> 65536)"; }

L2C_TARGET="${CARGO_TARGET_DIR:-$ROOT/target/compat-l2c}"
CARGO_TARGET_DIR="$L2C_TARGET" cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$W/kernel.log" 2>&1 \
    || { grep -E -A16 '^error' "$W/kernel.log" | head -60; rm -rf "$W"; fail "mansa-pc build"; }
export PC_EFI="$L2C_TARGET/x86_64-unknown-uefi/debug/mansa-pc.efi"
[ -r "$PC_EFI" ] || { rm -rf "$W"; fail "$PC_EFI missing"; }

openssl genpkey -algorithm ED25519 -out "$W/tls/key.pem" 2>/dev/null
openssl pkcs8 -topk8 -nocrypt -in "$W/tls/key.pem" -outform DER -out "$W/tls/key.der" 2>/dev/null
openssl req -new -x509 -key "$W/tls/key.pem" -subj "/CN=afrisovera.local" \
    -addext "subjectAltName=DNS:afrisovera.local" -days 1460 -out "$W/tls/cert.pem" 2>/dev/null
openssl x509 -in "$W/tls/cert.pem" -outform DER -out "$W/tls/cert.der" 2>/dev/null
"$PY" -c 'import os,sys; open(sys.argv[1],"wb").write(os.urandom(32))' "$W/tls/drive.key"

export PC_CPU="${PC_CPU:-max}"
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"

IMG="$W/nvme.img"
head -c 16777216 /dev/zero > "$IMG"
NVME="-drive file=$IMG,if=none,format=raw,id=d0 -device nvme,serial=afril2c,drive=d0"
FW_BASE="-fw_cfg name=opt/afrisovera/test-grants,string=1 -fw_cfg name=opt/afrisovera/test-sc8b-cert,file=$W/tls/cert.der -fw_cfg name=opt/afrisovera/test-sc8b-key,file=$W/tls/key.der -fw_cfg name=opt/afrisovera/test-sc8b-drivekey,file=$W/tls/drive.key"
FW_L2C="$FW_BASE -fw_cfg name=opt/afrisovera/test-l2c-bridge,file=$W/daraja-linux.bin -fw_cfg name=opt/afrisovera/test-l2c-hello,file=$W/cells/hello.cpio -fw_cfg name=opt/afrisovera/test-l2c-escape,file=$W/cells/escape.cpio -fw_cfg name=opt/afrisovera/test-l2c-loop,file=$W/cells/loop.cpio -fw_cfg name=opt/afrisovera/test-l2c-nia,file=$W/cells/niacell.nia"
clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//'; }

echo "  --- boot 0: format AFRIVFS2 on 16 MiB NVMe ---"
qemu-system-aarch64 -M virt -m 256M -display none $NVME \
    -serial "tcp:127.0.0.1:6440,server,nowait" -qmp "tcp:127.0.0.1:6441,server,nowait" &
QPID=$!
timeout 120 $PY -u scripts/lib/cell-keys.py 6440 6441 "$W" "claimdisk nvme" "vfsformat v1" > "$W/b0a.log" 2>&1
kill "$QPID" 2> /dev/null; wait "$QPID" 2> /dev/null
CODE="$(clean "$W/b0a.log" | sed -n 's/^vfsformat: to go ahead, type: vfsformat v1 yes \([0-9]*\)$/\1/p' | head -1)"
[ -n "$CODE" ] || { clean "$W/b0a.log" | tail -25; rm -rf "$W"; fail "vfsformat code"; }
qemu-system-aarch64 -M virt -m 256M -display none $NVME \
    -serial "tcp:127.0.0.1:6440,server,nowait" -qmp "tcp:127.0.0.1:6441,server,nowait" &
QPID=$!
timeout 120 $PY -u scripts/lib/cell-keys.py 6440 6441 "$W" "vfsformat v1 yes $CODE" "sync" > "$W/b0b.log" 2>&1
kill "$QPID" 2> /dev/null; wait "$QPID" 2> /dev/null

run_leg() {
    local name="$1" sport="$2" qport="$3" extra_qemu="$4" seed_cmds="$5" mode="$6"
    local PFILE="$W/$name.port" GFILE="$W/$name.go" DFILE="$W/$name.done" FFILE="$W/$name.fail" PLOG="$W/$name.peer.log" SLOG="$W/$name.boot.log"
    $PY -u scripts/pc-compat-l2c-peer.py --mode "$mode" "$PFILE" "$GFILE" "$DFILE" "$FFILE" "$W/tls/cert.pem" > "$PLOG" 2>&1 &
    local PEER_PID=$!
    for _ in $(seq 1 40); do [ -s "$PFILE" ] && break; sleep 0.1; done
    local WPORT="$(cat "$PFILE" 2> /dev/null)"
    [ -n "$WPORT" ] || { kill "$PEER_PID" 2> /dev/null; echo "peer never bound port ($name)"; return 1; }
    eval "qemu-system-aarch64 -M virt -m 256M -display none $extra_qemu -netdev socket,id=n0,connect=127.0.0.1:$WPORT -device virtio-net-device,netdev=n0 -serial tcp:127.0.0.1:$sport,server,nowait -qmp tcp:127.0.0.1:$qport,server,nowait &"
    local QPID=$!
    timeout 240 $PY - "$sport" "$GFILE" "$DFILE" "$FFILE" "$seed_cmds" > "$SLOG" 2>&1 << 'PYDRV'
import importlib.util, os, socket, sys, time
sport, gofile, donefile, failfile, seed_cmds = int(sys.argv[1]), sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5]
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
    out = drain_to(s, buf, sd.PROMPT, timeout=90)
    print(out.decode(errors="replace"), end="", flush=True)
s.sendall(b"afrihost\n")
acc = bytearray()
deadline = time.time() + 45
r80, r443, r53 = False, False, False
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
with open(gofile, "w") as f:
    f.write("go\n")
end_w = time.time() + 180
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
    kill "$QPID" 2> /dev/null; wait "$QPID" 2> /dev/null
    wait "$PEER_PID" 2> /dev/null
    local PRC=$?
    echo "  --- $name peer (rc=$PRC) ---"
    sed 's/^/  | /' "$PLOG"
    if [ "$PRC" -ne 0 ] || [ ! -f "$DFILE" ] || [ -f "$FFILE" ]; then
        echo "  --- $name serial log (tail 100) ---"
        clean "$SLOG" | tail -100 | sed 's/^/  | /'
        return 1
    fi
    return 0
}

bad=0
_f() { echo "  FAIL: $1"; bad=1; }

echo "  --- boot 1: >= 12 /app/<cell> HTTPS TLS 1.3 + AppWork + EACCES + .nia + 5s timeout ---"
run_leg b1 6442 6443 "$NVME $FW_L2C" "afrihostseed sc8b;afrihostseed l2c" main || _f "boot 1 main matrix"
S1="$(clean "$W/b1.boot.log")"
grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$S1" && _f "boot 1 kernel panicked"
grep -aq '\[afri-httpd\] exit 0' <<< "$S1" || _f "boot 1 afri-httpd exit 0 missing"
grep -aqE '^\[afrihost\] 2 ended; sockets open 0/0/0; frames in use ([0-9]+) before and \1 after \(ok\)$' <<< "$S1" \
    || { grep -aE '^\[afrihost\]' <<< "$S1" | sed 's/^/  | /'; _f "boot 1 frame/socket leak"; }

echo "  --- boot 2: cold reboot /work/counter.txt persistence ---"
run_leg b2 6444 6445 "$NVME $FW_BASE" "" persist || _f "boot 2 cold reboot persistence"
S2="$(clean "$W/b2.boot.log")"
grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$S2" && _f "boot 2 kernel panicked"
grep -aqE '^\[afrihost\] 2 ended; sockets open 0/0/0; frames in use ([0-9]+) before and \1 after \(ok\)$' <<< "$S2" \
    || _f "boot 2 frame/socket leak"

echo "  --- boot 3: vfs1-trial read-only refuses /work write (-EROFS) ---"
run_leg b3 6446 6447 "$NVME $FW_BASE -fw_cfg name=opt/afrisovera/vfs1-trial,string=1" "" trial || _f "boot 3 trial RO check"
S3="$(clean "$W/b3.boot.log")"
grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$S3" && _f "boot 3 kernel panicked"
grep -aqE '^\[afrihost\] 2 ended; sockets open 0/0/0; frames in use ([0-9]+) before and \1 after \(ok\)$' <<< "$S3" \
    || _f "boot 3 frame/socket leak"

rm -f "$IMG"
if [ "$bad" -eq 0 ]; then
    rm -rf "$W"
    echo "PC COMPAT L2C TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC COMPAT L2C TEST FAILED"
exit 1
