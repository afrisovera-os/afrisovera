#!/usr/bin/env bash
# pc-win0 (Daraja stage W0, AFR-0001 7.8): end-to-end Windows PE32+ console bridge test on AfriSovera.
#   1. Compiles tests/compat/win/{win_hello0,win_file0}.c and tests/compat/win_afri/{win_caps0,win_raw_sys0}.c with
#      x86_64-w64-mingw32-gcc using the exact deterministic flags in compat-ref.yml (-nostdlib, --dynamicbase,
#      --nxcompat, -e mainCRTStartup, -lkernel32);
#   2. Packs DARAJA02 cpio newc bundles containing tests/compat/bundle/data/* and daraja/argv;
#   3. Builds userland/daraja-win for x86_64-unknown-none, verifies daraja-win.bin <= 65,536 bytes;
#   4. Builds mansa-pc with --features pc,win0 and boots QEMU (-cpu max, ports 6216/6217);
#   5. Grades win_hello0 (exit 7, stdout, stderr), win_file0 (exit 0, ReadFile EOF TRUE+0, LastError 0/183/87),
#      win_caps0 (all sandbox/error/8MiB cap checks PASS), and win_raw_sys0 (raw syscall outside STUB_DLL_RANGE refused,
#      exit 127). Compares against tests/compat/ref/win/ if golden references are present.
#   scripts/pc-win0-test.sh
set -uo pipefail
cd "$(dirname "$0")/.."
ROOT="$PWD"
T="${TMPDIR:-/tmp}"
fail() { echo "  FAIL: $*"; echo "PC WIN0 TEST FAILED"; exit 1; }
PY=python3; command -v python3 > /dev/null || PY=python

echo "  --- 1. mingw-w64 compilation ---"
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

B="$ROOT/build/win0"
rm -rf "$B"; mkdir -p "$B/bin" "$B/bundles"

for c in tests/compat/win/*.c tests/compat/win_afri/*.c; do
    n="$(basename "${c%.c}")"
    x86_64-w64-mingw32-gcc -O2 -nostdlib -s \
        -Wl,--no-insert-timestamp,--dynamicbase,--nxcompat,-e,mainCRTStartup \
        -ffile-prefix-map="$PWD"=. \
        -o "$B/bin/$n.exe" "$c" -lkernel32 \
        || fail "mingw-w64 failed to compile $c"
    sha="$(sha256sum "$B/bin/$n.exe" | cut -d' ' -f1)"
    printf '%s\n' "$sha" > "$B/bin/$n.sha256"
    echo "  $n.exe: $(stat -c %s "$B/bin/$n.exe") bytes, sha256 $sha"
done

echo "  --- 2. DARAJA02 bundles ---"
"$PY" - "$B/bin" "$ROOT/tests/compat/bundle" "$B/bundles" <<'EOF' || fail "bundle packing failed"
import os, sys
bindir, files, out = sys.argv[1], sys.argv[2], sys.argv[3]
PROGS = ["win_hello0", "win_file0", "win_caps0", "win_raw_sys0"]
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

for prog in PROGS:
    buf = bytearray()
    add_data_tree(buf)
    entry(buf, "daraja", 0o040755, b"")
    exe_name = prog + ".exe"
    entry(buf, "daraja/argv", 0o100644, exe_name.encode() + b"\0")
    entry(buf, exe_name, 0o100755, open(os.path.join(bindir, exe_name), "rb").read())
    entry(buf, "TRAILER!!!", 0, b"")
    open(os.path.join(out, prog + ".cpio"), "wb").write(buf)
    print("  %s.cpio: %d bytes" % (prog, len(buf)))
EOF

echo "  --- 3. daraja-win bridge ---"
rustup target add x86_64-unknown-none > /dev/null 2>&1 || true
RUSTFLAGS="-C link-arg=--apply-dynamic-relocs" cargo build --release \
    --manifest-path userland/daraja-win/Cargo.toml --target x86_64-unknown-none --bin daraja-win > "$T/win-bridge.log" 2>&1 \
    || { grep -E -A12 '^error' "$T/win-bridge.log" | head -60; fail "daraja-win did not build"; }
OC="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/llvm-objcopy"
"$OC" -O binary userland/daraja-win/target/x86_64-unknown-none/release/daraja-win "$B/daraja-win.bin" \
    || fail "llvm-objcopy"
size=$(stat -c %s "$B/daraja-win.bin")
echo "  daraja-win.bin: $size bytes, sha256 $(sha256sum "$B/daraja-win.bin" | cut -d' ' -f1)"
[ "$size" -le 65536 ] || fail "daraja-win.bin is $size bytes, exceeds 65,536 B limit"

echo "  --- 4. kernel with win0 ---"
WIN0_TARGET="${CARGO_TARGET_DIR:-$ROOT/target/win0}"
DARAJA_WIN_BRIDGE_BIN="$B/daraja-win.bin" DARAJA_WIN_BUNDLE_DIR="$B/bundles" \
    CARGO_TARGET_DIR="$WIN0_TARGET" cargo build -p mansa-kernel --bin mansa-pc --features pc,win0 --target x86_64-unknown-uefi > "$T/win-kernel.log" 2>&1 \
    || { grep -E -A20 '^error' "$T/win-kernel.log" | head -60; fail "kernel did not build with win0"; }
PC_EFI="$WIN0_TARGET/x86_64-unknown-uefi/debug/mansa-pc.efi"
[ -r "$PC_EFI" ] || fail "$PC_EFI was not built"

echo "  --- 5. boot: win_hello0, win_file0, win_caps0, win_raw_sys0 ---"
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
W="$(mktemp -d "$T/pc-win0.XXXXXX")"
cp "$VARS" "$W/vars.fd"
mkdir -p "$W/stick/EFI/BOOT"
cp "$PC_EFI" "$W/stick/EFI/BOOT/BOOTX64.EFI"
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
export AFRISH_CMD_QUIET="${AFRISH_CMD_QUIET:-120}" AFRISH_CMD_CEILING="${AFRISH_CMD_CEILING:-240}"
"$REALQ" -M q35 -cpu max -m 256M -display none -nic none \
    -drive "if=pflash,format=raw,unit=0,readonly=on,file=$OVMF" \
    -drive "if=pflash,format=raw,unit=1,file=$W/vars.fd" \
    -drive "format=raw,file=fat:rw:$W/stick" \
    -serial "tcp:127.0.0.1:6216,server,nowait" -qmp "tcp:127.0.0.1:6217,server,nowait" &
Q=$!
AFRISH_BOOT_GRACE="${AFRISH_BOOT_GRACE:-10}" "$PY" scripts/shell-demo.py 6216 6217 "$W/shot.png" \
    "win win_hello0" "win win_file0" "win win_caps0" "win win_raw_sys0" > "$W/boot.log" 2>&1
kill "$Q" 2> /dev/null
wait "$Q" 2> /dev/null
tr -d '\r' < "$W/boot.log" | grep -aE '^\[daraja(-win)?\]' | sed 's/^/  | /'

echo "  --- 6. grade W0 runs ---"
"$PY" - "$W/boot.log" "$ROOT/tests/compat/ref/win" "$B/bin" <<'EOF' || { echo "  logs kept in $W"; fail "W0 grading failed"; }
import os, sys

log_text = open(sys.argv[1], "rb").read().decode("utf-8", "replace")
ref_dir = sys.argv[2]
bin_dir = sys.argv[3]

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

# 1. win_hello0
s_hello = section("win_hello0")
assert s_hello is not None, "win_hello0 missing begin/end"
o1, o2, ex = parse(s_hello)
want_h1 = b"hello from a Windows program\nGetCommandLineW: non-empty\n"
want_h2 = b"this line is on stderr\n"
if o1 != want_h1 or o2 != want_h2 or ex != 7:
    print(f"FAIL win_hello0: exit={ex} out1={o1!r} out2={o2!r}")
    ok = False
else:
    print("  win_hello0: PASS (exit 7, stdout + stderr matched)")

# 2. win_file0
s_file = section("win_file0")
assert s_file is not None, "win_file0 missing begin/end"
o1, o2, ex = parse(s_file)
want_f1 = (
    b"Habari ya asubuhi. Good morning from the bundle.\n"
    b"eof: TRUE 0\n"
    b"create_always_new: err=0\n"
    b"open_always_existing: err=183\n"
    b"Daraja W0 file\n"
    b"lasterror_preserved: err=87\n"
)
if o1 != want_f1 or o2 != b"" or ex != 0:
    print(f"FAIL win_file0: exit={ex} out1={o1!r} out2={o2!r}")
    ok = False
else:
    print("  win_file0: PASS (exit 0, ReadFile EOF TRUE+0, LastError 0/183/87)")

# 3. win_caps0 (AfriSovera-only sandbox checks)
s_caps = section("win_caps0")
assert s_caps is not None, "win_caps0 missing begin/end"
o1, o2, ex = parse(s_caps)
caps_txt = o1.decode("utf-8", "replace")
if ": FAIL" in caps_txt or "win_caps0 failures=0" not in caps_txt or ex != 0:
    print(f"FAIL win_caps0: exit={ex} out1={caps_txt!r}")
    ok = False
else:
    print(f"  win_caps0: PASS ({caps_txt.count(': PASS')} checks passed, exit 0)")

# 4. win_raw_sys0 (raw syscall outside STUB_DLL_RANGE must be killed with exit 127)
s_raw = section("win_raw_sys0")
assert s_raw is not None, "win_raw_sys0 missing begin/end"
raw_joined = "\n".join(s_raw)
_, _, ex_raw = parse(s_raw)
if "[daraja-win] raw syscall refused outside stub DLLs" not in raw_joined or ex_raw != 127:
    print(f"FAIL win_raw_sys0: exit={ex_raw} lines={s_raw!r}")
    ok = False
else:
    print("  win_raw_sys0: PASS (raw .exe syscall refused outside STUB_DLL_RANGE, exit 127)")

# 5. Optional golden Windows reference check when tests/compat/ref/win/ is committed
if os.path.isdir(ref_dir):
    for prog, got1, got2, got_ex in [("win_hello0", *parse(s_hello)), ("win_file0", *parse(s_file))]:
        r_sha = os.path.join(ref_dir, prog + ".sha256")
        if os.path.isfile(r_sha):
            want_sha = open(r_sha).read().strip()
            built_sha = open(os.path.join(bin_dir, prog + ".sha256")).read().strip()
            if want_sha != built_sha:
                print(f"FAIL {prog} golden sha256 mismatch: built={built_sha} ref={want_sha}")
                ok = False
            for ext, got in [("out1", got1), ("out2", got2)]:
                want = open(os.path.join(ref_dir, f"{prog}.{ext}"), "rb").read()
                if got != want:
                    print(f"FAIL {prog} golden {ext} mismatch: got={got!r} ref={want!r}")
                    ok = False
            want_ex = int(open(os.path.join(ref_dir, f"{prog}.exit"), "rb").read().decode().strip())
            if got_ex != want_ex:
                print(f"FAIL {prog} golden exit mismatch: got={got_ex} ref={want_ex}")
                ok = False

sys.exit(0 if ok else 1)
EOF

rm -rf "$W"
echo "PC WIN0 TEST PASSED"
exit 0
