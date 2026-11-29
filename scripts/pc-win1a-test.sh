#!/usr/bin/env bash
# pc-win1a (Daraja stage W1a, AFR-0001 7.8): end-to-end Windows mingw-w64 CRT console test on AfriSovera
# WITHOUT -nostdlib (0 kernel changes: maps test bundles onto win0's 4 bundle slots via DARAJA_WIN_BUNDLE_DIR).
#   1. Compiles tests/compat/win1a/{win_crt1a,win_heap1a,win_wx1a,win_rip1a}.c with x86_64-w64-mingw32-gcc
#      WITHOUT -nostdlib (-O2 -s -Wl,--no-insert-timestamp,--dynamicbase,--nxcompat);
#   2. Packs DARAJA02 cpio newc bundles with tests/compat/bundle/data/*, daraja/argv, and daraja/env;
#   3. Builds userland/daraja-win for x86_64-unknown-none, verifies daraja-win.bin <= 65,536 bytes;
#   4. Builds mansa-pc with --features pc,win0 into target/win1a and boots QEMU (-cpu max, ports 6218/6219);
#   5. Grades win_crt1a (argc/argv, env, stdio, fopen/seek/read/remove, TLS, QPC), win_heap1a (multi-MiB heap stress +
#      >32 MiB OOM -> NULL + ERROR_NOT_ENOUGH_MEMORY=8), win_wx1a (VirtualAlloc/Protect/Free + strict W^X
#      ERROR_ACCESS_DENIED=5 on all PAGE_EXECUTE*), and win_rip1a (raw syscall outside common_ret_va killed exit 127).
#   scripts/pc-win1a-test.sh
set -uo pipefail
cd "$(dirname "$0")/.."
ROOT="$PWD"
T="${TMPDIR:-/tmp}"
fail() { echo "  FAIL: $*"; echo "PC WIN1A TEST FAILED"; exit 1; }
PY=python3; command -v python3 > /dev/null || PY=python

echo "  --- 1. mingw-w64 CRT compilation (no -nostdlib) ---"
if ! command -v x86_64-w64-mingw32-gcc > /dev/null 2>&1; then
    if [ "$(id -u)" -eq 0 ]; then
        DEBIAN_FRONTEND=noninteractive apt-get update -qq > /dev/null 2>&1 || true
        DEBIAN_FRONTEND=noninteractive apt-get install -y -qq gcc-mingw-w64-x86-64-posix > /dev/null 2>&1 \
            || fail "could not install gcc-mingw-w64-x86-64-posix"
    else
        sudo DEBIAN_FRONTEND=noninteractive apt-get update -qq > /dev/null 2>&1 || true
        sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq gcc-mingw-w64-x86-64-posix > /dev/null 2>&1 \
            || fail "could not install gcc-mingw-w64-x86-64-posix"
    fi
fi

B="$ROOT/build/win1a"
rm -rf "$B"; mkdir -p "$B/bin" "$B/bundles"

for c in tests/compat/win1a/*.c; do
    n="$(basename "${c%.c}")"
    x86_64-w64-mingw32-gcc -O2 -s \
        -Wl,--no-insert-timestamp,--dynamicbase,--nxcompat \
        -ffile-prefix-map="$PWD"=. \
        -o "$B/bin/$n.exe" "$c" \
        || fail "mingw-w64 CRT failed to compile $c"
    sha="$(sha256sum "$B/bin/$n.exe" | cut -d' ' -f1)"
    printf '%s\n' "$sha" > "$B/bin/$n.sha256"
    echo "  $n.exe: $(stat -c %s "$B/bin/$n.exe") bytes, sha256 $sha"
done

echo "  --- 2. DARAJA02 bundles ---"
"$PY" - "$B/bin" "$ROOT/tests/compat/bundle" "$B/bundles" <<'EOF' || fail "bundle packing failed"
import os, sys
bindir, files, out = sys.argv[1], sys.argv[2], sys.argv[3]
# Map W1a programs onto win0's 4 slots so kernel/ stays 0 lines changed.
SLOTS = [
    ("win_hello0", "win_crt1a", b"win_crt1a.exe\0alpha\0beta\0", b"AFRI_W1A=karibu_win\nDARAJA_STAGE=W1a\n"),
    ("win_file0",  "win_heap1a", b"win_heap1a.exe\0", b"AFRI_W1A=karibu_win\n"),
    ("win_caps0",  "win_wx1a", b"win_wx1a.exe\0", b"AFRI_W1A=karibu_win\n"),
    ("win_raw_sys0", "win_rip1a", b"win_rip1a.exe\0", b""),
]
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

def add_data_tree(buf):
    data_root = os.path.join(files, "data")
    entry(buf, "data", 0o040755, b"")
    for cur, dirs, filenames in os.walk(data_root):
        dirs.sort()
        filenames.sort()
        rel_cur = os.path.relpath(cur, files).replace(os.sep, "/")
        for d in dirs:
            entry(buf, rel_cur + "/" + d, 0o040755, b"")
        for f in filenames:
            p = os.path.join(cur, f)
            entry(buf, rel_cur + "/" + f, 0o100644, open(p, "rb").read())

for slot_name, prog, argv_bytes, env_bytes in SLOTS:
    buf = bytearray()
    add_data_tree(buf)
    entry(buf, "daraja", 0o040755, b"")
    exe_name = prog + ".exe"
    entry(buf, "daraja/argv", 0o100644, argv_bytes)
    if env_bytes:
        entry(buf, "daraja/env", 0o100644, env_bytes)
    entry(buf, exe_name, 0o100755, open(os.path.join(bindir, exe_name), "rb").read())
    entry(buf, "TRAILER!!!", 0, b"")
    open(os.path.join(out, slot_name + ".cpio"), "wb").write(buf)
    print("  %s.cpio (%s): %d bytes" % (slot_name, prog, len(buf)))
EOF

echo "  --- 3. daraja-win bridge ---"
rustup target add x86_64-unknown-none > /dev/null 2>&1 || true
DW_TARGET="${CARGO_TARGET_DIR:-$ROOT/userland/daraja-win/target}"
CARGO_TARGET_DIR="$DW_TARGET" RUSTFLAGS="-C link-arg=--apply-dynamic-relocs" cargo build --release \
    --manifest-path userland/daraja-win/Cargo.toml --target x86_64-unknown-none --bin daraja-win > "$T/win1a-bridge.log" 2>&1 \
    || { grep -E -A12 '^error' "$T/win1a-bridge.log" | head -60; fail "daraja-win did not build"; }
OC="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/llvm-objcopy"
"$OC" -O binary "$DW_TARGET/x86_64-unknown-none/release/daraja-win" "$B/daraja-win.bin" \
    || fail "llvm-objcopy"
size=$(stat -c %s "$B/daraja-win.bin")
echo "  daraja-win.bin: $size bytes, sha256 $(sha256sum "$B/daraja-win.bin" | cut -d' ' -f1)"
[ "$size" -le 65536 ] || fail "daraja-win.bin is $size bytes, exceeds 65,536 B limit"

echo "  --- 4. kernel with win0 slots (target/win1a) ---"
WIN1A_TARGET="${CARGO_TARGET_DIR:-$ROOT/target/win1a}"
DARAJA_WIN_BRIDGE_BIN="$B/daraja-win.bin" DARAJA_WIN_BUNDLE_DIR="$B/bundles" \
    CARGO_TARGET_DIR="$WIN1A_TARGET" cargo build -p mansa-kernel --bin mansa-pc --features pc,win0 --target x86_64-unknown-uefi > "$T/win1a-kernel.log" 2>&1 \
    || { grep -E -A20 '^error' "$T/win1a-kernel.log" | head -60; fail "kernel did not build with win0"; }
PC_EFI="$WIN1A_TARGET/x86_64-unknown-uefi/debug/mansa-pc.efi"
[ -r "$PC_EFI" ] || fail "$PC_EFI was not built"

echo "  --- 5. boot: win_crt1a, win_heap1a, win_wx1a, win_rip1a ---"
for d in "${QEMU_DIR:-}" "$HOME/qemu/bin"; do
    [ -n "$d" ] || continue
    [ -x "$d/qemu-system-x86_64" ] && { PATH="$d:$PATH"; break; }
done
command -v qemu-system-x86_64 > /dev/null || fail "harness: qemu-system-x86_64 not on PATH"
REALQ="$(command -v qemu-system-x86_64)"
QDIR="$(dirname "$REALQ")"
OVMF=""; VARS=""
for d in "$QDIR/../share/qemu" "$QDIR/share" /usr/share/qemu; do
    if [ -z "$OVMF" ] && [ -r "$d/edk2-x86_64-code.fd" ] && [ -r "$d/edk2-i386-vars.fd" ]; then
        OVMF="$d/edk2-x86_64-code.fd"; VARS="$d/edk2-i386-vars.fd"; fi
done
[ -n "$OVMF" ] || fail "harness: no x86-64 UEFI firmware"
W="$(mktemp -d "$T/pc-win1a.XXXXXX")"
cp "$VARS" "$W/vars.fd"
mkdir -p "$W/stick/EFI/BOOT"
cp "$PC_EFI" "$W/stick/EFI/BOOT/BOOTX64.EFI"
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
export AFRISH_CMD_QUIET="${AFRISH_CMD_QUIET:-120}" AFRISH_CMD_CEILING="${AFRISH_CMD_CEILING:-240}"
"$REALQ" -M q35 -cpu max -m 256M -display none -nic none \
    -drive "if=pflash,format=raw,unit=0,readonly=on,file=$OVMF" \
    -drive "if=pflash,format=raw,unit=1,file=$W/vars.fd" \
    -drive "format=raw,file=fat:rw:$W/stick" \
    -serial "tcp:127.0.0.1:6218,server,nowait" -qmp "tcp:127.0.0.1:6219,server,nowait" &
Q=$!
AFRISH_BOOT_GRACE="${AFRISH_BOOT_GRACE:-10}" "$PY" scripts/shell-demo.py 6218 6219 "$W/shot.png" \
    "win win_hello0" "win win_file0" "win win_caps0" "win win_raw_sys0" > "$W/boot.log" 2>&1
kill "$Q" 2> /dev/null
wait "$Q" 2> /dev/null
tr -d '\r' < "$W/boot.log" | grep -aE '^\[daraja(-win)?\]' | sed 's/^/  | /'

echo "  --- 6. grade W1a runs ---"
"$PY" - "$W/boot.log" <<'EOF' || { echo "  logs kept in $W"; fail "W1a grading failed"; }
import sys

log_text = open(sys.argv[1], "rb").read().decode("utf-8", "replace")

def section(name):
    begin, end = f"[daraja] win {name}: begin", f"[daraja] win {name}: end"
    out, inside = [], False
    for line in log_text.splitlines():
        line = line.rstrip("\r")
        if line.startswith(begin):
            inside, out = True, []
            continue
        if line.startswith(end):
            return out if inside else None
        if inside:
            out.append(line)
    return None

def parse(lines):
    out1, out2, exitc = bytearray(), bytearray(), None
    for l in lines:
        if l.startswith("[daraja] out1 "):
            out1 += bytes.fromhex(l[len("[daraja] out1 "):].strip())
        elif l.startswith("[daraja] out2 "):
            out2 += bytes.fromhex(l[len("[daraja] out2 "):].strip())
        elif l.startswith("[daraja] exit "):
            exitc = int(l.split()[2])
    return bytes(out1), bytes(out2), exitc

ok = True

# 1. win_crt1a (slot win_hello0)
s1 = section("win_hello0")
assert s1 is not None, "win_crt1a missing begin/end"
o1, o2, ex = parse(s1)
o1s = o1.decode("utf-8", "replace")
o2s = o2.decode("utf-8", "replace")
if ex != 0 or "crt_args: argc=3 a1=alpha a2=beta" not in o1s or "crt_env: karibu_win" not in o1s \
   or "win_crt1a: PASS" not in o1s or o2s != "crt_stderr: ok\n":
    print(f"FAIL win_crt1a: exit={ex} out1={o1s!r} out2={o2s!r}")
    ok = False
else:
    print("  win_crt1a: PASS (mingw-w64 CRT startup, argc/argv, env, stdio, file seek/read/remove, TLS, QPC)")

# 2. win_heap1a (slot win_file0)
s2 = section("win_file0")
assert s2 is not None, "win_heap1a missing begin/end"
o1, o2, ex = parse(s2)
o1s = o1.decode("utf-8", "replace")
if ex != 0 or "win_heap1a: heap-alive PASS" not in o1s:
    print(f"FAIL win_heap1a: exit={ex} out1={o1s!r}")
    ok = False
else:
    print("  win_heap1a: PASS (10 MiB ProcessHeap + CRT malloc/realloc/free + OOM ERROR_NOT_ENOUGH_MEMORY=8)")

# 3. win_wx1a (slot win_caps0)
s3 = section("win_caps0")
assert s3 is not None, "win_wx1a missing begin/end"
o1, o2, ex = parse(s3)
o1s = o1.decode("utf-8", "replace")
if ex != 0 or "win_wx1a: PASS" not in o1s:
    print(f"FAIL win_wx1a: exit={ex} out1={o1s!r}")
    ok = False
else:
    print("  win_wx1a: PASS (VirtualAlloc/Protect/Free + strict W^X ERROR_ACCESS_DENIED=5)")

# 4. win_rip1a (slot win_raw_sys0)
s4 = section("win_raw_sys0")
assert s4 is not None, "win_rip1a missing begin/end"
raw_joined = "\n".join(s4)
_, _, ex_raw = parse(s4)
if "[daraja-win] raw syscall refused outside stub DLLs" not in raw_joined or ex_raw != 127:
    print(f"FAIL win_rip1a: exit={ex_raw} lines={s4!r}")
    ok = False
else:
    print("  win_rip1a: PASS (raw .exe syscall outside common_ret_va refused, exit 127)")

sys.exit(0 if ok else 1)
EOF

rm -rf "$W"
echo "PC WIN1A TEST PASSED"
exit 0
