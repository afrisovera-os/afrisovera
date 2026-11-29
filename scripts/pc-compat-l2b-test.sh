#!/usr/bin/env bash
# pc-compat-l2b (Daraja Stage L2b): end-to-end proof inside QEMU x86_64 with zero kernel changes:
#   1. Dynamic binary -> libdep_a.so -> libdep_b.so (transitive DT_NEEDED depth >= 2, --rosegment PROT_READ, /work I/O, W^X);
#   2. Dynamic binary -> libcyc_a.so <-> libcyc_b.so (DT_NEEDED cycle deduplication);
#   3. Unmodified lua 5.4.7 dynamically linked against liblua.so + ld-musl-x86_64.so.1 running lua2b.lua (Linux parity);
#   4. Hostile L2b negative bundles (DT_NEEDED .., /, missing .so, depth > 4, > 16 libs, > 16 direct DT_NEEDED, .so with PT_INTERP).
# Maps test bundles onto compat0's existing bundle slots via DARAJA_BUNDLE_DIR so kernel/ stays 0 lines changed.
#   scripts/pc-compat-l2b-test.sh
set -uo pipefail
cd "$(dirname "$0")/.."
ROOT="$PWD"
T="${TMPDIR:-/tmp}"
fail() { echo "  FAIL: $*"; echo "PC COMPAT L2B TEST FAILED"; exit 1; }
PY=python3; command -v python3 > /dev/null || PY=python

MUSL_VER=1.2.5
MUSL_URL="https://musl.libc.org/releases/musl-$MUSL_VER.tar.gz"
MUSL_SHA256="a9a118bbe84d8764da0ea0d28b3ab3fae8477fc7e4085d90102b8596fc7c75e4"
MUSL_SECOND=(
    "https://raw.githubusercontent.com/alpinelinux/aports/3.22-stable/main/musl/APKBUILD"
    "https://raw.githubusercontent.com/alpinelinux/aports/3.21-stable/main/musl/APKBUILD"
    "https://gitlab.alpinelinux.org/alpine/aports/-/raw/3.22-stable/main/musl/APKBUILD"
)

LUA_VER=5.4.7
LUA_URL="https://www.lua.org/ftp/lua-$LUA_VER.tar.gz"
LUA_SHA256="9fbf5e28ef86c69858f6d3d34eccc32e911c1a28b4120ff3e84aaa70cfbf1e30"
LUA_SECOND=(
    "https://raw.githubusercontent.com/alpinelinux/aports/3.21-stable/main/lua5.4/APKBUILD"
    "https://raw.githubusercontent.com/alpinelinux/aports/3.22-stable/main/lua5.4/APKBUILD"
)

W="$(mktemp -d "$T/pc-compat-l2b.XXXXXX")"
B="$ROOT/build/compat-l2b"
REF="$W/ref"
SO="$W/so"
rm -rf "$B"; mkdir -p "$B/bundles" "$REF" "$SO"

echo "  --- 1. musl $MUSL_VER (shared ld-musl-x86_64.so.1) ---"
curl -fsSL --retry 3 -o "$W/musl.tgz" "$MUSL_URL" || fail "could not fetch $MUSL_URL"
got256="$(sha256sum "$W/musl.tgz" | cut -d' ' -f1)"
got512="$(sha512sum "$W/musl.tgz" | cut -d' ' -f1)"
[ "$got256" = "$MUSL_SHA256" ] || fail "musl sha256 $got256 != $MUSL_SHA256"
second=""
for u in "${MUSL_SECOND[@]}"; do
    curl -fsSL --retry 2 -A "afrisovera-ci" -o "$W/msecond" "$u" 2> /dev/null || continue
    second="$(grep -E "^[0-9a-f]{128}  musl-$MUSL_VER\.tar\.gz$" "$W/msecond" | cut -d' ' -f1 | head -1)"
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
LD_MUSL="$W/musl/lib/libc.so"
[ -x "$CC" ] && [ -r "$LD_MUSL" ] || fail "musl-gcc or libc.so missing"

echo "  --- 2. helper .so chain + cycle .so pair + lua $LUA_VER (liblua.so + dynamic lua) ---"
"$CC" -fPIC -Os -c "tests/compat/l2b/libdep_b.c" -o "$W/libdep_b.o" || fail "libdep_b.c"
"$CC" -shared -Wl,-soname,libdep_b.so -Wl,-z,separate-code,-z,relro,-z,now \
    -o "$SO/libdep_b.so" "$W/libdep_b.o" || fail "libdep_b.so"
# Confirm --rosegment emitted a leading non-exec PF_R PT_LOAD at offset 0x000000
phdrs_b="$(readelf -lW "$SO/libdep_b.so")"
grep -qE 'LOAD\s+0x0+.*R\s' <<< "$phdrs_b" || fail "libdep_b.so missing --rosegment PF_R PT_LOAD[0]"

"$CC" -fPIC -Os -c "tests/compat/l2b/libdep_a.c" -o "$W/libdep_a.o" || fail "libdep_a.c"
"$CC" -shared -Wl,-soname,libdep_a.so -Wl,-z,separate-code,-z,relro,-z,now \
    -L"$SO" -ldep_b -o "$SO/libdep_a.so" "$W/libdep_a.o" || fail "libdep_a.so"

"$CC" -pie -fPIE -Os -Wl,-z,separate-code,-z,relro,-z,now -Wl,--dynamic-linker,/lib/ld-musl-x86_64.so.1 \
    -Wl,-rpath-link,"$SO" -L"$SO" -ldep_a -o "$REF/l2b_chain" "tests/compat/l2b/l2b_chain.c" 2> "$W/l2b_chain.log" \
    || { cat "$W/l2b_chain.log"; fail "l2b_chain build"; }
"$CC" -pie -fPIE -Os -Wl,-z,separate-code,-z,relro,-z,now -Wl,--dynamic-linker,/lib/ld-musl-x86_64.so.1 \
    -Wl,-rpath-link,"$SO" -L"$SO" -ldep_a -o "$REF/l2b_wx" "tests/compat/l2b/l2b_wx.c" 2> "$W/l2b_wx.log" \
    || { cat "$W/l2b_wx.log"; fail "l2b_wx build"; }

# Cycle pair: libcyc_a.so <-> libcyc_b.so
"$CC" -fPIC -Os -c "tests/compat/l2b/libcyc_b.c" -o "$W/libcyc_b.o" || fail "libcyc_b.c"
"$CC" -shared -Wl,-soname,libcyc_b.so -Wl,--unresolved-symbols=ignore-all -o "$SO/libcyc_b.so" "$W/libcyc_b.o" || fail "libcyc_b seed"
"$CC" -fPIC -Os -c "tests/compat/l2b/libcyc_a.c" -o "$W/libcyc_a.o" || fail "libcyc_a.c"
"$CC" -shared -Wl,-soname,libcyc_a.so -Wl,-z,separate-code,-z,relro,-z,now -Wl,-rpath-link,"$SO" -L"$SO" -lcyc_b -o "$SO/libcyc_a.so" "$W/libcyc_a.o" || fail "libcyc_a.so"
"$CC" -shared -Wl,-soname,libcyc_b.so -Wl,-z,separate-code,-z,relro,-z,now -Wl,-rpath-link,"$SO" -L"$SO" -lcyc_a -o "$SO/libcyc_b.so" "$W/libcyc_b.o" || fail "libcyc_b.so"
"$CC" -pie -fPIE -Os -Wl,-z,separate-code,-z,relro,-z,now -Wl,--dynamic-linker,/lib/ld-musl-x86_64.so.1 \
    -Wl,-rpath-link,"$SO" -L"$SO" -lcyc_a -o "$REF/l2b_cycle" "tests/compat/l2b/l2b_cycle.c" 2> "$W/l2b_cycle.log" \
    || { cat "$W/l2b_cycle.log"; fail "l2b_cycle build"; }

# Fetch & verify Lua 5.4.7
curl -fsSL --retry 3 -o "$W/lua.tgz" "$LUA_URL" || fail "could not fetch $LUA_URL"
lua256="$(sha256sum "$W/lua.tgz" | cut -d' ' -f1)"
lua512="$(sha512sum "$W/lua.tgz" | cut -d' ' -f1)"
[ "$lua256" = "$LUA_SHA256" ] || fail "lua sha256 $lua256 != $LUA_SHA256"
lsecond=""
for u in "${LUA_SECOND[@]}"; do
    curl -fsSL --retry 2 -A "afrisovera-ci" -o "$W/lsecond" "$u" 2> /dev/null || continue
    lsecond="$(grep -E "^[0-9a-f]{128}  lua-$LUA_VER\.tar\.gz$" "$W/lsecond" | cut -d' ' -f1 | head -1)"
    [ -n "$lsecond" ] && break
done
if [ -n "$lsecond" ]; then
    [ "$lsecond" = "$lua512" ] || fail "lua sha512 mismatch against Alpine APKBUILD"
fi
tar -xzf "$W/lua.tgz" -C "$W" || fail "could not unpack lua"
mkdir -p "$W/luao"
for c in "$W/lua-$LUA_VER"/src/*.c; do
    case "$(basename "$c")" in lua.c|luac.c) continue ;; esac
    "$CC" -fPIC -std=gnu99 -O2 -DLUA_USE_POSIX -c "$c" -o "$W/luao/$(basename "${c%.c}").o" 2> "$W/lua-cc.log" \
        || { cat "$W/lua-cc.log"; fail "lua compile $(basename "$c")"; }
done
"$CC" -shared -Wl,-soname,liblua.so -Wl,-z,separate-code,-z,relro,-z,now \
    -o "$SO/liblua.so" "$W"/luao/*.o -lm 2> "$W/liblua-ld.log" \
    || { cat "$W/liblua-ld.log"; fail "liblua.so link"; }
"$CC" -pie -fPIE -std=gnu99 -O2 -DLUA_USE_POSIX -Wl,-z,separate-code,-z,relro,-z,now \
    -Wl,--dynamic-linker,/lib/ld-musl-x86_64.so.1 \
    "$W/lua-$LUA_VER/src/lua.c" -Wl,-rpath-link,"$SO" -L"$SO" -llua -lm -o "$REF/lua" 2> "$W/lua-ld.log" \
    || { cat "$W/lua-ld.log"; fail "dynamic lua link"; }
grep -q 'liblua\.so' <<< "$(readelf -d "$REF/lua")" || fail "dynamic lua missing DT_NEEDED liblua.so"

# Negative chain generators: depth 5 chain + 17-lib fanout
"$CC" -x c -shared -fPIC -Wl,-soname,libd5.so -o "$SO/libd5.so" - <<< 'int f5(void){return 5;}'
"$CC" -x c -shared -fPIC -Wl,-soname,libd4.so -Wl,-rpath-link,"$SO" -L"$SO" -ld5 -o "$SO/libd4.so" - <<< 'extern int f5(void);int f4(void){return f5()+1;}'
"$CC" -x c -shared -fPIC -Wl,-soname,libd3.so -Wl,-rpath-link,"$SO" -L"$SO" -ld4 -o "$SO/libd3.so" - <<< 'extern int f4(void);int f3(void){return f4()+1;}'
"$CC" -x c -shared -fPIC -Wl,-soname,libd2.so -Wl,-rpath-link,"$SO" -L"$SO" -ld3 -o "$SO/libd2.so" - <<< 'extern int f3(void);int f2(void){return f3()+1;}'
"$CC" -x c -shared -fPIC -Wl,-soname,libd1.so -Wl,-rpath-link,"$SO" -L"$SO" -ld2 -o "$SO/libd1.so" - <<< 'extern int f2(void);int f1(void){return f2()+1;}'
"$CC" -x c -pie -fPIE -Wl,--dynamic-linker,/lib/ld-musl-x86_64.so.1 -Wl,-rpath-link,"$SO" -L"$SO" -ld1 -o "$REF/hostile_depth5" - <<< 'extern int f1(void);int main(void){return f1();}'

LFLAGS_15=""
CALLS_15=""
for i in $(seq -w 1 17); do
    "$CC" -x c -shared -fPIC -Wl,-soname,libm_${i}.so -o "$SO/libm_${i}.so" - <<< "int sm_${i}(void){return $((10#$i));}"
    if [ "$((10#$i))" -le 15 ]; then
        LFLAGS_15="$LFLAGS_15 -lm_${i}"
        CALLS_15="$CALLS_15 sm_${i}()+"
    fi
done
"$CC" -x c -shared -fPIC -Wl,-soname,libm_hub.so -Wl,-rpath-link,"$SO" -L"$SO" $LFLAGS_15 -o "$SO/libm_hub.so" - <<< 'int shub(void){return 1;}'
"$CC" -x c -pie -fPIE -Wl,--dynamic-linker,/lib/ld-musl-x86_64.so.1 -Wl,-rpath-link,"$SO" -L"$SO" -lm_hub -lm_16 -o "$REF/hostile_17trans" - <<< 'extern int shub(void);extern int sm_16(void);int main(void){return shub()+sm_16();}'

LFLAGS_17=""
for i in $(seq -w 1 17); do
    LFLAGS_17="$LFLAGS_17 -lm_${i}"
done
"$CC" -x c -pie -fPIE -Wl,--dynamic-linker,/lib/ld-musl-x86_64.so.1 -Wl,-rpath-link,"$SO" -L"$SO" $LFLAGS_17 -o "$REF/hostile_dt17" - <<< 'int main(void){return 0;}'

echo "  --- 3. Linux reference runs ---"
EXECV='import os, sys; os.execve(sys.argv[1], sys.argv[2:], {})'
run_ref() {
    local name="$1"; shift
    rm -rf "$W/run"; cp -r tests/compat/bundle "$W/run"
    mkdir -p "$W/run/work"
    cp tests/compat/l2b/lua2b.lua "$W/run/data/lua1.lua"
    ( cd "$W/run" && "$PY" -c "$EXECV" "$@" < /dev/null > "$REF/$name.out1" 2> "$REF/$name.out2" ); echo $? > "$REF/$name.exit"
}
run_ref l2b_chain "$LD_MUSL" ld-musl --library-path "$SO" "$REF/l2b_chain"
run_ref l2b_cycle "$LD_MUSL" ld-musl --library-path "$SO" "$REF/l2b_cycle"
run_ref lua2b "$LD_MUSL" ld-musl --library-path "$SO" "$REF/lua" data/lua1.lua
for p in l2b_chain l2b_cycle lua2b; do
    [ "$(cat "$REF/$p.exit")" = 0 ] || { cat "$REF/$p.out1" "$REF/$p.out2"; fail "$p failed on Linux reference"; }
    grep -q "${p}: PASS" "$REF/$p.out1" || { cat "$REF/$p.out1"; fail "$p missing PASS line on Linux"; }
    echo "  ref $p: exit 0, stdout $(wc -c < "$REF/$p.out1") bytes"
done

echo "  --- 4. DARAJA02 bundles (including hostile L2b negative tests) ---"
"$PY" - "$REF" "$SO" "$LD_MUSL" "$ROOT/tests/compat/bundle" "$B/bundles" <<'EOF' || fail "bundle packing failed"
import os, struct, sys

ref, sodir, ld_musl_path, bundle_src, out = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5]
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
            if rel_cur == "data" and f == "lua1.lua":
                continue
            entry(buf, rel_cur + "/" + f, 0o100644, open(os.path.join(cur, f), "rb").read())
    entry(buf, "data/lua1.lua", 0o100644, open("tests/compat/l2b/lua2b.lua", "rb").read())

def make_bundle(slot_name, argv_bytes, prog_name, prog_bytes, libs, prefix_only=False):
    buf = bytearray()
    add_data_tree(buf)
    entry(buf, "daraja", 0o040755, b"")
    if not prefix_only:
        entry(buf, "daraja/argv", 0o100644, argv_bytes)
    entry(buf, prog_name, 0o100755, prog_bytes)
    entry(buf, "lib", 0o040755, b"")
    entry(buf, "lib/ld-musl-x86_64.so.1", 0o100755, ld_bytes)
    for lib_name, lib_data in libs:
        entry(buf, "lib/" + lib_name, 0o100755, lib_data)
    if not prefix_only:
        entry(buf, "TRAILER!!!", 0, b"")
    open(os.path.join(out, slot_name + ".cpio"), "wb").write(buf)
    print(f"  {slot_name}.cpio ({prog_name}): {len(buf)} bytes")

def slib(name):
    return (name, open(os.path.join(sodir, name), "rb").read())

def patch_needed(elf_bytes, old, new):
    assert len(old) == len(new)
    assert old in elf_bytes, f"{old!r} not in binary"
    return elf_bytes.replace(old, new, 1)

ld_bytes = open(ld_musl_path, "rb").read()
chain_bytes = open(os.path.join(ref, "l2b_chain"), "rb").read()
wx_bytes = open(os.path.join(ref, "l2b_wx"), "rb").read()
cycle_bytes = open(os.path.join(ref, "l2b_cycle"), "rb").read()
lua_bytes = open(os.path.join(ref, "lua"), "rb").read()
depth5_bytes = open(os.path.join(ref, "hostile_depth5"), "rb").read()
t17_bytes = open(os.path.join(ref, "hostile_17trans"), "rb").read()
dt17_bytes = open(os.path.join(ref, "hostile_dt17"), "rb").read()

make_bundle("hello0", b"l2b_chain\0", "l2b_chain", chain_bytes, [slib("libdep_a.so"), slib("libdep_b.so")])
make_bundle("fault0", b"l2b_cycle\0", "l2b_cycle", cycle_bytes, [slib("libcyc_a.so"), slib("libcyc_b.so")])
make_bundle("lua_base", b"", "lua", lua_bytes, [slib("liblua.so")], prefix_only=True)
make_bundle("sqlite3_base", b"", "sqlite3", wx_bytes, [slib("libdep_a.so"), slib("libdep_b.so")], prefix_only=True)
make_bundle("mprot0", b"hostile_dotdot\0", "hostile_dotdot", patch_needed(chain_bytes, b"libdep_a.so\0", b"../dep_a.so\0"), [slib("libdep_a.so"), slib("libdep_b.so")])
make_bundle("mprot1", b"hostile_slash\0", "hostile_slash", patch_needed(chain_bytes, b"libdep_a.so\0", b"sub/depa.so\0"), [slib("libdep_a.so"), slib("libdep_b.so")])
make_bundle("clock1", b"hostile_missing\0", "hostile_missing", chain_bytes, [slib("libdep_a.so")])
make_bundle("fs0", b"hostile_depth5\0", "hostile_depth5", depth5_bytes, [slib(f"libd{i}.so") for i in range(1, 6)])
libs17 = [slib("libm_hub.so")] + [slib(f"libm_{i:02d}.so") for i in range(1, 17)]
make_bundle("fs1", b"hostile_17trans\0", "hostile_17trans", t17_bytes, libs17)
make_bundle("fs2", b"hostile_dt17\0", "hostile_dt17", dt17_bytes, [slib(f"libm_{i:02d}.so") for i in range(1, 18)])
make_bundle("bench0", b"hostile_so_interp\0", "hostile_so_interp", chain_bytes, [("libdep_a.so", chain_bytes), slib("libdep_b.so")])

for dummy in ("busybox_base",):
    open(os.path.join(out, dummy + ".cpio"), "wb").write(b"")
EOF

echo "  --- 5. daraja-linux bridge + compat0 kernel ---"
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

L2B_TARGET="${CARGO_TARGET_DIR:-$ROOT/target/compat-l2b}"
DARAJA_BRIDGE_BIN="$B/daraja-linux.bin" DARAJA_BUNDLE_DIR="$B/bundles" \
    CARGO_TARGET_DIR="$L2B_TARGET" cargo build -p mansa-kernel --bin mansa-pc --features pc,compat0 --target x86_64-unknown-uefi > "$W/kernel-build.log" 2>&1 \
    || { grep -E -A20 '^error' "$W/kernel-build.log" | head -60; fail "kernel compat0 build"; }
PC_EFI="$L2B_TARGET/x86_64-unknown-uefi/debug/mansa-pc.efi"
[ -r "$PC_EFI" ] || fail "$PC_EFI missing"

echo "  --- 6. QEMU x86_64 boot ---"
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
    -serial "tcp:127.0.0.1:5498,server,nowait" -qmp "tcp:127.0.0.1:5499,server,nowait" &
Q=$!
AFRISH_BOOT_GRACE="${AFRISH_BOOT_GRACE:-10}" "$PY" scripts/shell-demo.py 5498 5499 "$W/shot.png" \
    "linux hello0" "linux fault0" "linux lua" "linux sqlite3" \
    "linux mprot0" "linux mprot1" "linux clock1" "linux fs0" "linux fs1" "linux fs2" "linux bench0" > "$W/boot.log" 2>&1
kill "$Q" 2> /dev/null
wait "$Q" 2> /dev/null
tr -d '\r' < "$W/boot.log" | grep -aE '^\[daraja\] (linux|exit|bridge stopped|P[0-9] ended)' | sed 's/^/  | /'

echo "  --- 7. verify L2b parity & hostile refusals ---"
"$PY" - "$W/boot.log" "$REF" <<'EOF' || { echo "  logs kept in $W"; fail "L2b grading failed"; }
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

for slot, ref_name in (("hello0", "l2b_chain"), ("fault0", "l2b_cycle"), ("lua", "lua2b")):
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
    ("mprot0", "hostile_dotdot", "afri-elf refused it"),
    ("mprot1", "hostile_slash", "afri-elf refused it"),
    ("clock1", "hostile_missing_so", "missing in bundle /lib"),
    ("fs0", "hostile_depth5", "exceeds MAX_SO_DEPTH"),
    ("fs1", "hostile_17trans", "exceeds MAX_SHARED_LIBS"),
    ("fs2", "hostile_dt17", "afri-elf refused it"),
    ("bench0", "hostile_so_interp", "without PT_INTERP"),
):
    sec = section(slot)
    assert sec is not None, f"{slot} ({label}) missing begin/end"
    o1, o2, ex, stopped = parse(sec)
    assert not o1 and not o2 and ex is None, f"{label} unexpectedly ran guest code"
    assert stopped and any(want_msg in s for s in stopped), f"{label} missing '{want_msg}' in {stopped}"
    assert any("ended by its bridge, code 127" in l for l in sec), f"{label} missing kill code 127"
    print(f"  PASS {label} ({slot}): refused ({stopped[0]})")

sec_wx = section("sqlite3")
assert sec_wx is not None, "sqlite3 (l2b_wx) missing begin/end"
o1, o2, ex, stopped = parse(sec_wx)
assert not stopped and ex == 0, f"l2b_wx stopped={stopped} exit={ex}"
assert o1 == b"l2b_wx: EACCES PASS\n", f"l2b_wx out1 {o1!r}"
print("  PASS l2b_wx (sqlite3): post-start PROT_EXEC refused with EACCES")
EOF

rm -rf "$W" "$B"
echo "PC COMPAT L2B TEST PASSED"
exit 0
