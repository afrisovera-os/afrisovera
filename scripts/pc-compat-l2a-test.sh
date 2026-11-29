#!/usr/bin/env bash
# pc-compat-l2a (Daraja Stage L2a): end-to-end proof inside QEMU x86_64 with zero kernel changes:
#   1. 256-byte 4 KiB-page-clipped read_path at a mapped page edge before a PROT_NONE guard page (l2a_path);
#   2. static-PIE ET_DYN without PT_INTERP (l2a_spie);
#   3. dynamic ET_DYN + PT_INTERP (/lib/ld-musl-x86_64.so.1) with -Wl,-z,relro,-z,now (l2a_dyn);
#   4. hostile ELF negative checks (.. in PT_INTERP, recursive PT_INTERP, ET_EXEC interpreter, post-start PROT_EXEC).
# Maps these test bundles onto compat0's existing bundle slots via DARAJA_BUNDLE_DIR so kernel/ stays 0 lines changed.
#   scripts/pc-compat-l2a-test.sh
set -uo pipefail
cd "$(dirname "$0")/.."
ROOT="$PWD"
T="${TMPDIR:-/tmp}"
fail() { echo "  FAIL: $*"; echo "PC COMPAT L2A TEST FAILED"; exit 1; }
PY=python3; command -v python3 > /dev/null || PY=python

MUSL_VER=1.2.5
MUSL_URL="https://musl.libc.org/releases/musl-$MUSL_VER.tar.gz"
MUSL_SHA256="a9a118bbe84d8764da0ea0d28b3ab3fae8477fc7e4085d90102b8596fc7c75e4"
SECOND_SOURCES=(
    "https://raw.githubusercontent.com/alpinelinux/aports/3.22-stable/main/musl/APKBUILD"
    "https://raw.githubusercontent.com/alpinelinux/aports/3.21-stable/main/musl/APKBUILD"
    "https://gitlab.alpinelinux.org/alpine/aports/-/raw/3.22-stable/main/musl/APKBUILD"
)
LINK_AT=0x10000400000

W="$(mktemp -d "$T/pc-compat-l2a.XXXXXX")"
B="$ROOT/build/compat-l2a"
REF="$W/ref"
rm -rf "$B"; mkdir -p "$B/bundles" "$REF"

echo "  --- 1. musl $MUSL_VER (shared + static-pie) ---"
curl -fsSL --retry 3 -o "$W/musl.tgz" "$MUSL_URL" || fail "could not fetch $MUSL_URL"
got256="$(sha256sum "$W/musl.tgz" | cut -d' ' -f1)"
got512="$(sha512sum "$W/musl.tgz" | cut -d' ' -f1)"
[ "$got256" = "$MUSL_SHA256" ] || fail "musl sha256 $got256 != $MUSL_SHA256"
second=""
for u in "${SECOND_SOURCES[@]}"; do
    curl -fsSL --retry 2 -A "afrisovera-ci" -o "$W/second" "$u" 2> /dev/null || continue
    second="$(grep -E "^[0-9a-f]{128}  musl-$MUSL_VER\.tar\.gz$" "$W/second" | cut -d' ' -f1 | head -1)"
    [ -n "$second" ] && break
done
if [ -n "$second" ]; then
    [ "$second" = "$got512" ] || fail "musl sha512 mismatch against Alpine APKBUILD"
fi
tar -xzf "$W/musl.tgz" -C "$W" || fail "could not unpack musl"
( cd "$W/musl-$MUSL_VER" && ./configure --prefix="$W/musl" > "$W/musl-cfg.log" 2>&1 \
    && make -j"$(nproc)" > "$W/musl-build.log" 2>&1 && make install > /dev/null 2>&1 ) \
    || { tail -25 "$W/musl-cfg.log" "$W/musl-build.log"; fail "musl build failed"; }
CC="$W/musl/bin/musl-gcc"
L="$W/musl/lib"
LD_MUSL="$L/libc.so"
[ -x "$CC" ] && [ -r "$LD_MUSL" ] || fail "musl-gcc or libc.so missing"

echo "  --- 2. L2a test binaries + Linux reference ---"
"$CC" -static -no-pie -Os -nostartfiles -Wl,-Ttext-segment=$LINK_AT -Wl,--no-relax -Wl,--defsym=_DYNAMIC=$LINK_AT \
    -o "$REF/l2a_path" "$L/crt1.o" "$L/crti.o" "tests/compat/l2a_path.c" "$L/crtn.o" 2> "$W/l2a_path.cc.log" \
    || { cat "$W/l2a_path.cc.log"; fail "l2a_path build"; }

"$CC" -static -fPIE -Os -nostartfiles -Wl,-pie -Wl,--no-dynamic-linker -Wl,-z,text \
    -o "$REF/l2a_spie" "$L/rcrt1.o" "$L/crti.o" "tests/compat/l2a_spie.c" "$L/crtn.o" 2> "$W/l2a_spie.cc.log" \
    || { cat "$W/l2a_spie.cc.log"; fail "l2a_spie build"; }
grep -q 'Type: *DYN' <<< "$(readelf -h "$REF/l2a_spie")" || fail "l2a_spie is not ET_DYN"
grep -q 'INTERP' <<< "$(readelf -l "$REF/l2a_spie")" && fail "l2a_spie unexpectedly has PT_INTERP"
grep -q 'DYNAMIC' <<< "$(readelf -l "$REF/l2a_spie")" || fail "l2a_spie missing PT_DYNAMIC"

for p in l2a_dyn l2a_dyn_wx; do
    "$CC" -pie -fPIE -Os -Wl,-z,relro,-z,now -Wl,--dynamic-linker,/lib/ld-musl-x86_64.so.1 \
        -o "$REF/$p" "tests/compat/$p.c" 2> "$W/$p.cc.log" \
        || { cat "$W/$p.cc.log"; fail "$p build"; }
    grep -q 'Type: *DYN' <<< "$(readelf -h "$REF/$p")" || fail "$p is not ET_DYN"
    grep -q 'INTERP' <<< "$(readelf -l "$REF/$p")" || fail "$p missing PT_INTERP"
    grep -q 'ld-musl-x86_64.so.1' <<< "$(readelf -l "$REF/$p")" || fail "$p wrong PT_INTERP"
done

EXECV='import os, sys; os.execve(sys.argv[1], sys.argv[2:], {})'
run_ref() {
    local name="$1"; shift
    rm -rf "$W/run"; cp -r tests/compat/bundle "$W/run"
    rm -f /tmp/l2a_dyn.txt
    ( cd "$W/run" && "$PY" -c "$EXECV" "$@" < /dev/null > "$REF/$name.out1" 2> "$REF/$name.out2" ); echo $? > "$REF/$name.exit"
    rm -f /tmp/l2a_dyn.txt
}
run_ref l2a_path "$REF/l2a_path" l2a_path
run_ref l2a_spie "$REF/l2a_spie" l2a_spie
run_ref l2a_dyn "$LD_MUSL" ld-musl "$REF/l2a_dyn"
for p in l2a_path l2a_spie l2a_dyn; do
    [ "$(cat "$REF/$p.exit")" = 0 ] || { cat "$REF/$p.out1" "$REF/$p.out2"; fail "$p failed on Linux reference"; }
    grep -q "${p}: PASS" "$REF/$p.out1" || { cat "$REF/$p.out1"; fail "$p missing PASS line on Linux"; }
    echo "  ref $p: exit 0, stdout $(wc -c < "$REF/$p.out1") bytes"
done

echo "  --- 3. bundles (including hostile ELF negative tests) ---"
"$PY" - "$REF" "$LD_MUSL" "$ROOT/tests/compat/bundle" "$B/bundles" <<'EOF' || fail "bundle packing failed"
import os, struct, sys

ref, ld_musl_path, bundle_src, out = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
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
    data_root = os.path.join(bundle_src, "data")
    entry(buf, "data", 0o040755, b"")
    for cur, dirs, filenames in os.walk(data_root):
        dirs.sort()
        filenames.sort()
        rel_cur = os.path.relpath(cur, bundle_src).replace(os.sep, "/")
        for d in dirs:
            entry(buf, rel_cur + "/" + d, 0o040755, b"")
        for f in filenames:
            entry(buf, rel_cur + "/" + f, 0o100644, open(os.path.join(cur, f), "rb").read())

def make_bundle(slot_name, prog_name, prog_bytes, interp_bytes=None):
    buf = bytearray()
    add_data_tree(buf)
    entry(buf, "daraja", 0o040755, b"")
    entry(buf, "daraja/argv", 0o100644, prog_name.encode() + b"\0")
    entry(buf, prog_name, 0o100755, prog_bytes)
    if interp_bytes is not None:
        entry(buf, "lib", 0o040755, b"")
        entry(buf, "lib/ld-musl-x86_64.so.1", 0o100755, interp_bytes)
    entry(buf, "TRAILER!!!", 0, b"")
    open(os.path.join(out, slot_name + ".cpio"), "wb").write(buf)
    print(f"  {slot_name}.cpio ({prog_name}): {len(buf)} bytes")

def patch_pt_interp(elf_bytes, new_interp):
    b = bytearray(elf_bytes)
    phoff = struct.unpack_from("<Q", b, 32)[0]
    phentsize, phnum = struct.unpack_from("<HH", b, 54)
    for i in range(phnum):
        off = phoff + i * phentsize
        ptype = struct.unpack_from("<I", b, off)[0]
        if ptype == 3:  # PT_INTERP
            poff, filesz = struct.unpack_from("<Q16xQ", b, off + 8)
            assert len(new_interp) <= filesz, f"interp too long: {len(new_interp)} > {filesz}"
            b[poff:poff + len(new_interp)] = new_interp
            struct.pack_into("<Q", b, off + 32, len(new_interp))
            struct.pack_into("<Q", b, off + 40, len(new_interp))
            return bytes(b)
    raise RuntimeError("PT_INTERP not found")

ld_bytes = open(ld_musl_path, "rb").read()
dyn_bytes = open(os.path.join(ref, "l2a_dyn"), "rb").read()
path_bytes = open(os.path.join(ref, "l2a_path"), "rb").read()
spie_bytes = open(os.path.join(ref, "l2a_spie"), "rb").read()
wx_bytes = open(os.path.join(ref, "l2a_dyn_wx"), "rb").read()

make_bundle("hello0", "l2a_path", path_bytes)
make_bundle("fault0", "l2a_spie", spie_bytes)
make_bundle("bench0", "l2a_dyn", dyn_bytes, ld_bytes)
make_bundle("mprot0", "hostile_dotdot", patch_pt_interp(dyn_bytes, b"/lib/../etc/evil.so\0"), ld_bytes)
make_bundle("mprot1", "hostile_rec_interp", dyn_bytes, dyn_bytes)
make_bundle("clock1", "hostile_exec_interp", dyn_bytes, path_bytes)
make_bundle("fs0", "l2a_dyn_wx", wx_bytes, ld_bytes)

for dummy in ("fs1", "fs2", "lua_base", "sqlite3_base", "busybox_base"):
    open(os.path.join(out, dummy + ".cpio"), "wb").write(b"")
EOF

echo "  --- 4. bridge + compat0 kernel ---"
rustup target add x86_64-unknown-none > /dev/null 2>&1 || true
RUSTFLAGS="-C link-arg=--apply-dynamic-relocs" cargo build --release \
    --manifest-path userland/daraja-linux/Cargo.toml --target x86_64-unknown-none --bin daraja-linux > "$W/bridge-build.log" 2>&1 \
    || { grep -E -A12 '^error' "$W/bridge-build.log" | head -60; fail "daraja-linux build"; }
OC="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/llvm-objcopy"
"$OC" -O binary userland/daraja-linux/target/x86_64-unknown-none/release/daraja-linux "$B/daraja-linux.bin" \
    || fail "llvm-objcopy"
bsize=$(stat -c %s "$B/daraja-linux.bin")
echo "  daraja-linux.bin: $bsize bytes"
[ "$bsize" -le 65536 ] || fail "daraja-linux.bin is $bsize bytes (> 65536)"

L2A_TARGET="${CARGO_TARGET_DIR:-$ROOT/target/compat-l2a}"
DARAJA_BRIDGE_BIN="$B/daraja-linux.bin" DARAJA_BUNDLE_DIR="$B/bundles" \
    CARGO_TARGET_DIR="$L2A_TARGET" cargo build -p mansa-kernel --bin mansa-pc --features pc,compat0 --target x86_64-unknown-uefi > "$W/kernel-build.log" 2>&1 \
    || { grep -E -A20 '^error' "$W/kernel-build.log" | head -60; fail "kernel compat0 build"; }
PC_EFI="$L2A_TARGET/x86_64-unknown-uefi/debug/mansa-pc.efi"
[ -r "$PC_EFI" ] || fail "$PC_EFI missing"

echo "  --- 5. QEMU x86_64 boot ---"
for d in "${QEMU_DIR:-}" "$HOME/qemu/bin"; do
    [ -n "$d" ] || continue
    [ -x "$d/qemu-system-x86_64" ] && { PATH="$d:$PATH"; break; }
done
command -v qemu-system-x86_64 > /dev/null || fail "qemu-system-x86_64 not found"
REALQ="$(command -v qemu-system-x86_64)"
QDIR="$(dirname "$REALQ")"
OVMF=""; VARS=""
for d in "$QDIR/../share/qemu" "$QDIR/share" /usr/share/qemu; do
    if [ -z "$OVMF" ] && [ -r "$d/edk2-x86_64-code.fd" ] && [ -r "$d/edk2-i386-vars.fd" ]; then
        OVMF="$d/edk2-x86_64-code.fd"; VARS="$d/edk2-i386-vars.fd"; fi
done
[ -n "$OVMF" ] || fail "no x86-64 UEFI firmware"
cp "$VARS" "$W/vars.fd"
mkdir -p "$W/stick/EFI/BOOT"
cp "$PC_EFI" "$W/stick/EFI/BOOT/BOOTX64.EFI"
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
export AFRISH_CMD_QUIET="${AFRISH_CMD_QUIET:-120}" AFRISH_CMD_CEILING="${AFRISH_CMD_CEILING:-240}"
"$REALQ" -M q35 -cpu max -m 256M -display none -nic none \
    -drive "if=pflash,format=raw,unit=0,readonly=on,file=$OVMF" \
    -drive "if=pflash,format=raw,unit=1,file=$W/vars.fd" \
    -drive "format=raw,file=fat:rw:$W/stick" \
    -serial "tcp:127.0.0.1:5480,server,nowait" -qmp "tcp:127.0.0.1:5481,server,nowait" &
Q=$!
AFRISH_BOOT_GRACE="${AFRISH_BOOT_GRACE:-10}" "$PY" scripts/shell-demo.py 5480 5481 "$W/shot.png" \
    "linux hello0" "linux fault0" "linux bench0" "linux mprot0" "linux mprot1" "linux clock1" "linux fs0" > "$W/boot.log" 2>&1
kill "$Q" 2> /dev/null
wait "$Q" 2> /dev/null
tr -d '\r' < "$W/boot.log" | grep -aE '^\[daraja\] (linux|exit|bridge stopped|P[0-9] ended)' | sed 's/^/  | /'

echo "  --- 6. verify parity & hostile refusals ---"
"$PY" - "$W/boot.log" "$REF" <<'EOF' || fail "L2a grading failed"
import sys

log = open(sys.argv[1], "rb").read().decode("utf-8", "replace").replace("\r", "")
refdir = sys.argv[2]

def section(name):
    begin = f"[daraja] linux {name}: begin"
    end = f"[daraja] linux {name}: end"
    out, inside = [], False
    for line in log.splitlines():
        if line.startswith(begin):
            inside, out = True, []
            continue
        if line.startswith(end):
            return out if inside else None
        if inside:
            out.append(line)
    return None

def parse(lines):
    out1, out2, exitc, stopped = bytearray(), bytearray(), None, []
    for l in lines:
        if l.startswith("[daraja] out1 "):
            out1 += bytes.fromhex(l[len("[daraja] out1 "):].strip())
        elif l.startswith("[daraja] out2 "):
            out2 += bytes.fromhex(l[len("[daraja] out2 "):].strip())
        elif l.startswith("[daraja] exit "):
            exitc = int(l.split()[2])
        elif l.startswith("[daraja] bridge stopped: "):
            stopped.append(l[len("[daraja] bridge stopped: "):])
    return bytes(out1), bytes(out2), exitc, stopped

for slot, ref_name in (("hello0", "l2a_path"), ("fault0", "l2a_spie"), ("bench0", "l2a_dyn")):
    sec = section(slot)
    assert sec is not None, f"{slot} ({ref_name}) missing begin/end"
    o1, o2, ex, stopped = parse(sec)
    assert not stopped, f"{ref_name} bridge stopped: {stopped}"
    want_exit = int(open(f"{refdir}/{ref_name}.exit").read().strip())
    want_o1 = open(f"{refdir}/{ref_name}.out1", "rb").read()
    want_o2 = open(f"{refdir}/{ref_name}.out2", "rb").read()
    assert ex == want_exit, f"{ref_name} exit {ex} != {want_exit}"
    assert o1 == want_o1, f"{ref_name} out1 {o1!r} != {want_o1!r}"
    assert o2 == want_o2, f"{ref_name} out2 {o2!r} != {want_o2!r}"
    print(f"  PASS {ref_name} ({slot}): byte-equal to Linux (exit {ex}, stdout {len(o1)} B)")

for slot, label, want_msg in (
    ("mprot0", "hostile_dotdot", "invalid or unsafe PT_INTERP"),
    ("mprot1", "hostile_rec_interp", "without PT_INTERP"),
    ("clock1", "hostile_exec_interp", "interpreter must be ET_DYN"),
):
    sec = section(slot)
    assert sec is not None, f"{slot} ({label}) missing begin/end"
    o1, o2, ex, stopped = parse(sec)
    assert not o1 and not o2 and ex is None, f"{label} unexpectedly ran guest code"
    assert stopped and any(want_msg in s for s in stopped), f"{label} missing '{want_msg}' in {stopped}"
    assert any("ended by its bridge, code 127" in l for l in sec), f"{label} missing kill code 127"
    print(f"  PASS {label} ({slot}): refused ({stopped[0]})")

sec_wx = section("fs0")
assert sec_wx is not None, "fs0 (l2a_dyn_wx) missing begin/end"
o1, o2, ex, stopped = parse(sec_wx)
assert not stopped and ex == 0, f"l2a_dyn_wx stopped={stopped} exit={ex}"
assert o1 == b"l2a_dyn_wx: EACCES PASS\n", f"l2a_dyn_wx out1 {o1!r}"
print("  PASS l2a_dyn_wx (fs0): post-start PROT_EXEC refused with EACCES")
EOF

rm -rf "$W" "$B"
echo "PC COMPAT L2A TEST PASSED"
exit 0
