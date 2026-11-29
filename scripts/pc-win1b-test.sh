#!/usr/bin/env bash
# pc-win1b (Daraja stage W1b, AFR-0001 7.8): end-to-end capability-scoped Win32 file/arg & GetFileSizeEx proof
# on AfriSovera WITHOUT -nostdlib (0 kernel changes: maps test bundles onto win0's 4 slots via DARAJA_WIN_BUNDLE_DIR).
#   1. Compiles tests/compat/win1b/win_cli1b.c and tests/compat/win1a/win_rip1a.c with x86_64-w64-mingw32-gcc;
#   2. Packs DARAJA02 cpio newc bundles testing GetFileSizeEx (0x202B), /work I/O, MAX_ARGS/MAX_ENV=63,
#      ERROR_INVALID_NAME=123, ERROR_PATH_NOT_FOUND=3, deterministic ERROR_ACCESS_DENIED=5 (with and without
#      etc/afrihost/site.conf in bundle), and raw syscall RIP guard;
#   3. Builds daraja-win (<= 65,536 B), builds mansa-pc (--features pc,win0 into target/win1b), boots QEMU (6220/6221).
#   scripts/pc-win1b-test.sh
set -uo pipefail
cd "$(dirname "$0")/.."
ROOT="$PWD"
T="${TMPDIR:-/tmp}"
fail() { echo "  FAIL: $*"; echo "PC WIN1B TEST FAILED"; exit 1; }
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

B="$ROOT/build/win1b"
rm -rf "$B"; mkdir -p "$B/bin" "$B/bundles"

for c in tests/compat/win1b/win_cli1b.c tests/compat/win1a/win_rip1a.c; do
    n="$(basename "${c%.c}")"
    x86_64-w64-mingw32-gcc -O2 -s \
        -Wl,--no-insert-timestamp,--dynamicbase,--nxcompat \
        -ffile-prefix-map="$PWD"=. \
        -o "$B/bin/$n.exe" "$c" \
        || fail "mingw-w64 CRT failed to compile $c"
    sha="$(sha256sum "$B/bin/$n.exe" | cut -d' ' -f1)"
    echo "  $n.exe: $(stat -c %s "$B/bin/$n.exe") bytes, sha256 $sha"
done

echo "  --- 2. DARAJA02 bundles ---"
"$PY" - "$B/bin" "$ROOT/tests/compat/bundle" "$B/bundles" <<'EOF' || fail "bundle packing failed"
import os, sys
bindir, files, out = sys.argv[1], sys.argv[2], sys.argv[3]

env_65 = "".join(f"K{i:02d}=1\n" for i in range(65)).encode()
argv_65 = b"win_cli1b.exe\0--cap-args\0" + b"".join(f"a{i:02d}\0".encode() for i in range(2, 65))

SLOTS = [
    ("win_hello0",   "win_cli1b", b"win_cli1b.exe\0--mode\0w1b\0", b"AFRI_W1B=karibu_w1b\n", True),
    ("win_file0",    "win_cli1b", argv_65, env_65, False),
    ("win_caps0",    "win_cli1b", b"win_cli1b.exe\0--mode\0w1b\0", b"AFRI_W1B=karibu_w1b\n", False),
    ("win_raw_sys0", "win_rip1a", b"win_rip1a.exe\0", b"", False),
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

for slot_name, prog, argv_bytes, env_bytes, add_secret in SLOTS:
    buf = bytearray()
    add_data_tree(buf)
    if add_secret:
        # Placed outside data/ to verify W1b refuses with ERROR_ACCESS_DENIED=5 before lookup.
        entry(buf, "etc", 0o040755, b"")
        entry(buf, "etc/afrihost", 0o040755, b"")
        entry(buf, "etc/afrihost/site.conf", 0o100644, b"secret-token\n")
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
    --manifest-path userland/daraja-win/Cargo.toml --target x86_64-unknown-none --bin daraja-win > "$T/win1b-bridge.log" 2>&1 \
    || { grep -E -A12 '^error' "$T/win1b-bridge.log" | head -60; fail "daraja-win did not build"; }
OC="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/llvm-objcopy"
"$OC" -O binary "$DW_TARGET/x86_64-unknown-none/release/daraja-win" "$B/daraja-win.bin" \
    || fail "llvm-objcopy"
size=$(stat -c %s "$B/daraja-win.bin")
echo "  daraja-win.bin: $size bytes, sha256 $(sha256sum "$B/daraja-win.bin" | cut -d' ' -f1)"
[ "$size" -le 65536 ] || fail "daraja-win.bin is $size bytes, exceeds 65,536 B limit"

echo "  --- 4. kernel with win0 slots (target/win1b) ---"
WIN1B_TARGET="${CARGO_TARGET_DIR:-$ROOT/target/win1b}"
DARAJA_WIN_BRIDGE_BIN="$B/daraja-win.bin" DARAJA_WIN_BUNDLE_DIR="$B/bundles" \
    CARGO_TARGET_DIR="$WIN1B_TARGET" cargo build -p mansa-kernel --bin mansa-pc --features pc,win0 --target x86_64-unknown-uefi > "$T/win1b-kernel.log" 2>&1 \
    || { grep -E -A20 '^error' "$T/win1b-kernel.log" | head -60; fail "kernel did not build with win0"; }
PC_EFI="$WIN1B_TARGET/x86_64-unknown-uefi/debug/mansa-pc.efi"
[ -r "$PC_EFI" ] || fail "$PC_EFI was not built"

echo "  --- 5. boot QEMU (W1b suite) ---"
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
W="$(mktemp -d "$T/pc-win1b.XXXXXX")"
cp "$VARS" "$W/vars.fd"
mkdir -p "$W/stick/EFI/BOOT"
cp "$PC_EFI" "$W/stick/EFI/BOOT/BOOTX64.EFI"
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
export AFRISH_CMD_QUIET="${AFRISH_CMD_QUIET:-120}" AFRISH_CMD_CEILING="${AFRISH_CMD_CEILING:-240}"
"$REALQ" -M q35 -cpu max -m 256M -display none -nic none \
    -drive "if=pflash,format=raw,unit=0,readonly=on,file=$OVMF" \
    -drive "if=pflash,format=raw,unit=1,file=$W/vars.fd" \
    -drive "format=raw,file=fat:rw:$W/stick" \
    -serial "tcp:127.0.0.1:6220,server,nowait" -qmp "tcp:127.0.0.1:6221,server,nowait" &
Q=$!
AFRISH_BOOT_GRACE="${AFRISH_BOOT_GRACE:-10}" "$PY" scripts/shell-demo.py 6220 6221 "$W/shot.png" \
    "win win_hello0" "win win_file0" "win win_caps0" "win win_raw_sys0" > "$W/boot.log" 2>&1
kill "$Q" 2> /dev/null
wait "$Q" 2> /dev/null
tr -d '\r' < "$W/boot.log" | grep -aE '^\[daraja(-win)?\]' | sed 's/^/  | /'

echo "  --- 6. grade W1b runs ---"
"$PY" - "$W/boot.log" <<'EOF' || { echo "  logs kept in $W"; fail "W1b grading failed"; }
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

s1 = section("win_hello0")
assert s1 is not None, "win_hello0 missing begin/end"
o1, o2, ex = parse(s1)
o1s, o2s = o1.decode("utf-8", "replace"), o2.decode("utf-8", "replace")
if ex != 0 or "win_cli1b: greet_sz=49 work_sz=18 PASS" not in o1s or o2s != "w1b_stderr: ok\n":
    print(f"FAIL win_cli1b (present secret): exit={ex} out1={o1s!r} out2={o2s!r}")
    ok = False
else:
    print("  win_cli1b (win_hello0, with out-of-scope file in bundle): PASS")

s2 = section("win_file0")
assert s2 is not None, "win_file0 missing begin/end"
o1, o2, ex = parse(s2)
o1s = o1.decode("utf-8", "replace")
if ex != 0 or "win_cli1b_cap: argc=63 last=a62 envc=63 PASS" not in o1s:
    print(f"FAIL win_cli1b --cap-args: exit={ex} out1={o1s!r}")
    ok = False
else:
    print("  win_cli1b --cap-args (win_file0): PASS (argc=63, envc=63, NULL-terminated)")

s3 = section("win_caps0")
assert s3 is not None, "win_caps0 missing begin/end"
o1, o2, ex = parse(s3)
o1s = o1.decode("utf-8", "replace")
if ex != 0 or "win_cli1b: greet_sz=49 work_sz=18 PASS" not in o1s:
    print(f"FAIL win_cli1b (absent secret): exit={ex} out1={o1s!r}")
    ok = False
else:
    print("  win_cli1b (win_caps0, absent out-of-scope path -> same ERROR_ACCESS_DENIED=5): PASS")

s4 = section("win_raw_sys0")
assert s4 is not None, "win_raw_sys0 missing begin/end"
raw_joined = "\n".join(s4)
_, _, ex_raw = parse(s4)
if "[daraja-win] raw syscall refused outside stub DLLs" not in raw_joined or ex_raw != 127:
    print(f"FAIL win_rip1a: exit={ex_raw} lines={s4!r}")
    ok = False
else:
    print("  win_rip1a (win_raw_sys0): PASS (raw .exe syscall outside common_ret_va refused, exit 127)")

sys.exit(0 if ok else 1)
EOF

rm -rf "$W" "$B"
echo "PC WIN1B TEST PASSED"
exit 0
