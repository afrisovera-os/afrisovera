#!/usr/bin/env bash
# Verify Daraja-Mac (Daraja stage M1, AFR-0001 7.11):
#   1. Generates deterministic, path-free Mach-O x86-64 test binaries (mk-macho-test.py).
#   2. Packs DARAJA02 cpio bundles (hello1, file1, heap_time1, wx_rawsys1).
#   3. Builds userland/daraja-mac (<= 98,304 B) and mansa-pc (--features pc,mac0).
#   4. Boots QEMU (-cpu max), runs all 4 macOS binaries + raw-syscall trap, and grades against
#      captured native macOS golden outputs in tests/compat/ref/mac/.
#   scripts/pc-mac1-test.sh [--selftest]
set -uo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

PY=python3
command -v python3 > /dev/null || PY=python

fail() { echo "PC MAC1 TEST FAILED ($1)"; exit 1; }

grade() { # grade <serial log> <ref_dir>
    "$PY" - "$1" "$2" <<'PYEOF'
import os, sys

log = open(sys.argv[1], "rb").read().decode("utf-8", "replace")
ref = sys.argv[2]

def section(name):
    begin, end = f"[daraja] mac {name}: begin", f"[daraja] mac {name}: end"
    out, inside = [], False
    for ln in log.splitlines():
        ln = ln.rstrip("\r")
        if ln.startswith(begin):
            inside, out = True, []
            continue
        if ln.startswith(end):
            return out if inside else None
        if inside:
            out.append(ln)
    return None

def parse(lines):
    o1, o2, ex = bytearray(), bytearray(), None
    for l in lines:
        if l.startswith("[daraja] out1 "):
            o1 += bytes.fromhex(l[len("[daraja] out1 "):].strip())
        elif l.startswith("[daraja] out2 "):
            o2 += bytes.fromhex(l[len("[daraja] out2 "):].strip())
        elif l.startswith("[daraja] exit "):
            ex = int(l.split()[2])
    return bytes(o1), bytes(o2), ex

if "[pc] EXCEPTION" in log or "KERNEL PANIC" in log or "panicked at" in log:
    print("FAIL: kernel panic or exception in log")
    sys.exit(1)

ok = True
for name in ("mac_hello1", "mac_file1", "mac_heap_time1"):
    sec = section(name)
    if sec is None:
        print(f"FAIL {name}: missing begin/end")
        ok = False
        continue
    o1, o2, ex = parse(sec)
    want_o1 = open(os.path.join(ref, f"{name}.stdout"), "rb").read()
    want_rc = int(open(os.path.join(ref, f"{name}.rc"), "rb").read().decode().strip())
    want_err_p = os.path.join(ref, f"{name}.stderr")
    want_o2 = open(want_err_p, "rb").read() if os.path.exists(want_err_p) else b""
    if o1 != want_o1 or o2 != want_o2 or ex != want_rc:
        print(f"FAIL {name}: exit={ex} want={want_rc} o1={o1!r} want={want_o1!r} o2={o2!r} want={want_o2!r}")
        ok = False
    else:
        print(f"  {name}: PASS (exit={ex}, golden stdout/stderr matched)")

sec4 = section("mac_wx_rawsys1")
if sec4 is None:
    print("FAIL mac_wx_rawsys1: missing begin/end")
    ok = False
else:
    o1, _, ex = parse(sec4)
    want_wx = open(os.path.join(ref, "mac_wx_rawsys1.stdout"), "rb").read()
    if o1 != want_wx or "[daraja-mac] raw syscall refused outside libSystem stubs" not in "\n".join(sec4) or ex != 127:
        print(f"FAIL mac_wx_rawsys1: ex={ex} o1={o1!r} want={want_wx!r} sec={sec4!r}")
        ok = False
    else:
        print("  mac_wx_rawsys1: PASS (W^X PROT_RWX denied + raw syscall refused -> exit 127)")

sys.exit(0 if ok else 1)
PYEOF
}

selftest() {
    local D good_log pass=0 bad=0
    D="$(mktemp -d "${TMPDIR:-/tmp}/pc-mac1-selftest.XXXXXX")" || return 1
    python3_emit() {
        "$PY" - "$1" "$ROOT/tests/compat/ref/mac" "$2" <<'PYGEN'
import os, sys
p, ref, mode = sys.argv[1], sys.argv[2], sys.argv[3]
def hx(tag, data):
    return f"[daraja] {tag} {data.hex()}"
lines = []
for name in ("mac_hello1", "mac_file1", "mac_heap_time1"):
    o1 = open(os.path.join(ref, f"{name}.stdout"), "rb").read()
    rc = open(os.path.join(ref, f"{name}.rc"), "rb").read().strip().decode()
    ep = os.path.join(ref, f"{name}.stderr")
    o2 = open(ep, "rb").read() if os.path.exists(ep) else b""
    if mode == f"bad_{name}":
        o1 = b"WRONG\n"
    lines.append(f"[daraja] mac {name}: begin")
    lines.append(hx("out1", o1))
    if o2: lines.append(hx("out2", o2))
    lines.append(f"[daraja] exit {rc if mode != 'bad_rc' else '99'}")
    lines.append(f"[daraja] mac {name}: end")
wx_o1 = open(os.path.join(ref, "mac_wx_rawsys1.stdout"), "rb").read()
lines.append("[daraja] mac mac_wx_rawsys1: begin")
if mode != "bad_wx":
    lines.append(hx("out1", wx_o1))
if mode != "bad_rawsys":
    lines.append("[daraja-mac] raw syscall refused outside libSystem stubs")
    lines.append("[daraja] exit 127")
else:
    lines.append("[daraja] exit 0")
lines.append("[daraja] mac mac_wx_rawsys1: end")
if mode == "panic":
    lines.append("KERNEL PANIC: injected")
open(p, "w").write("\n".join(lines) + "\n")
PYGEN
    }
    python3_emit "$D/good" "good"
    if grade "$D/good" "$ROOT/tests/compat/ref/mac" > /dev/null; then pass=$((pass+1)); else echo "  FAIL good"; bad=$((bad+1)); fi
    for arm in bad_mac_hello1 bad_mac_file1 bad_rc bad_wx bad_rawsys panic; do
        python3_emit "$D/$arm" "$arm"
        if grade "$D/$arm" "$ROOT/tests/compat/ref/mac" > /dev/null; then echo "  FAIL $arm accepted"; bad=$((bad+1)); else pass=$((pass+1)); fi
    done
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ $bad -eq 0 ]
}

echo "== PC Daraja-Mac (mac0, M1) =="
echo "  --- 1. grader selftest ---"
selftest || fail "grader selftest"
[ "${1:-}" = "--selftest" ] && { echo "PC MAC1 SELFTEST ONLY"; exit 0; }

T="$(mktemp -d "${TMPDIR:-/tmp}/pc-mac1-work.XXXXXX")"
B="$T/build"
mkdir -p "$B/bin" "$B/bundles" "$B/tree/data" "$B/tree/tmp" "$B/tree/daraja"
cp "$ROOT/tests/compat/bundle/data/greeting.txt" "$B/tree/data/greeting.txt"

echo "  --- 2. build deterministic x86-64 Mach-O fixtures & cpio bundles ---"
"$PY" "$ROOT/scripts/lib/mk-macho-test.py" "$B/bin" || fail "mk-macho-test"

pack_bundle() { # pack_bundle <name> <bin> <env> <arg0> [arg1 ...]
    local name="$1" bin="$2" envv="$3"
    local out="$B/bundles/${name}.cpio"
    shift 3
    "$PY" - "$out" "$bin" "$B/tree/data/greeting.txt" "$envv" "$@" <<'PYCPIO'
import sys

out_p, bin_p, greet_p, env_str = sys.argv[1:5]
argv = sys.argv[5:]

def entry(name, mode, data, ino):
    ns = name.encode() + b"\x00"
    hdr = f"070701{ino:08x}{mode:08x}00000000000000000000000100000000{len(data):08x}00000000000000000000000000000000{len(ns):08x}00000000".encode()
    res = bytearray(hdr + ns)
    while len(res) % 4 != 0: res.append(0)
    res += data
    while len(res) % 4 != 0: res.append(0)
    return bytes(res)

ar = bytearray()
ar += entry("bin/app", 0o100755, open(bin_p, "rb").read(), 1)
ar += entry("data/greeting.txt", 0o100444, open(greet_p, "rb").read(), 2)
ar += entry("daraja/argv", 0o100644, b"\x00".join(a.encode() for a in argv) + b"\x00", 3)
if env_str:
    ar += entry("daraja/env", 0o100644, env_str.encode() + b"\n", 4)
ar += entry("TRAILER!!!", 0, b"", 0)
open(out_p, "wb").write(ar)
PYCPIO
}

pack_bundle "mac_hello1" "$B/bin/mac_hello1" "AFRI_MAC1=karibu_mac" "mac_hello1" "alpha" "beta"
pack_bundle "mac_file1" "$B/bin/mac_file1" "" "mac_file1"
pack_bundle "mac_heap_time1" "$B/bin/mac_heap_time1" "" "mac_heap_time1"
pack_bundle "mac_wx_rawsys1" "$B/bin/mac_wx_rawsys1" "" "mac_wx_rawsys1" "rawsys"

echo "  --- 3. build daraja-mac (<= 98,304 B) ---"
rustup target add x86_64-unknown-none > /dev/null 2>&1 || true
DM_TARGET="${CARGO_TARGET_DIR:-$ROOT/userland/daraja-mac/target}"
CARGO_TARGET_DIR="$DM_TARGET" RUSTFLAGS="-C link-arg=--apply-dynamic-relocs" cargo build --release --offline \
    --manifest-path userland/daraja-mac/Cargo.toml --target x86_64-unknown-none --bin daraja-mac > "$T/mac-bridge.log" 2>&1 \
    || { grep -E -A12 '^error' "$T/mac-bridge.log" | head -60; rm -rf "$T"; fail "daraja-mac did not build"; }
OC="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/llvm-objcopy"
"$OC" -O binary "$DM_TARGET/x86_64-unknown-none/release/daraja-mac" "$B/daraja-mac.bin" \
    || { rm -rf "$T"; fail "llvm-objcopy"; }
size=$(stat -c %s "$B/daraja-mac.bin" 2>/dev/null || stat -f %z "$B/daraja-mac.bin")
echo "  daraja-mac.bin: $size bytes"
[ "$size" -le 98304 ] || { rm -rf "$T"; fail "daraja-mac.bin $size > 98304"; }

echo "  --- 4. build kernel with mac0 ---"
MAC0_TARGET="${CARGO_TARGET_DIR:-$ROOT/target/mac0}"
DARAJA_MAC_BRIDGE_BIN="$B/daraja-mac.bin" DARAJA_MAC_BUNDLE_DIR="$B/bundles" \
    CARGO_TARGET_DIR="$MAC0_TARGET" cargo build --offline -p mansa-kernel --bin mansa-pc --features pc,mac0 --target x86_64-unknown-uefi > "$T/mac-kernel.log" 2>&1 \
    || { grep -E -A20 '^error' "$T/mac-kernel.log" | head -60; rm -rf "$T"; fail "kernel did not build with mac0"; }
PC_EFI="$MAC0_TARGET/x86_64-unknown-uefi/debug/mansa-pc.efi"
[ -r "$PC_EFI" ] || { rm -rf "$T"; fail "missing $PC_EFI"; }

echo "  --- 5. boot QEMU & run mac1 suite ---"
for d in "${QEMU_DIR:-}" "$HOME/qemu/bin"; do
    [ -n "$d" ] || continue
    [ -x "$d/qemu-system-x86_64" ] && { PATH="$d:$PATH"; break; }
done
command -v qemu-system-x86_64 > /dev/null || { rm -rf "$T"; fail "qemu-system-x86_64 not on PATH"; }
REALQ="$(command -v qemu-system-x86_64)"
QDIR="$(dirname "$REALQ")"
OVMF=""; VARS=""
for d in "$QDIR/../share/qemu" "$QDIR/share" /usr/share/qemu /opt/homebrew/share/qemu; do
    if [ -z "$OVMF" ] && [ -r "$d/edk2-x86_64-code.fd" ] && [ -r "$d/edk2-i386-vars.fd" ]; then
        OVMF="$d/edk2-x86_64-code.fd"; VARS="$d/edk2-i386-vars.fd"; fi
done
[ -n "$OVMF" ] || { rm -rf "$T"; fail "no x86-64 UEFI firmware"; }
W="$T/qemu"
mkdir -p "$W/stick/EFI/BOOT"
cp "$VARS" "$W/vars.fd"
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
    "mac mac_hello1" "mac mac_file1" "mac mac_heap_time1" "mac mac_wx_rawsys1" > "$W/boot.log" 2>&1
kill "$Q" 2> /dev/null
wait "$Q" 2> /dev/null
tr -d '\r' < "$W/boot.log" | grep -aE '^\[daraja(-mac)?\]' | sed 's/^/  | /'

if grade "$W/boot.log" "$ROOT/tests/compat/ref/mac"; then
    rm -rf "$T"
    echo "PC MAC1 TEST PASSED"
    exit 0
fi
echo "  logs kept in $T"
echo "PC MAC1 TEST FAILED"
exit 1
