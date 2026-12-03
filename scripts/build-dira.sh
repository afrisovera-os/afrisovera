#!/usr/bin/env bash
# Build Dira, the ring-3 web browser for the PC (userland/dira, Dira M3 S4 / W16-B+), and write:
#   kernel/src/pc/dira-x86_64.bin   the raw program, linked at the PC's user code address
#   kernel/src/pc/dira_bin.rs       its SHA-256, the SHA-256 of the source it was built from, and the toolchain
# Uses a canonical /tmp/dira-canon directory with flock + CARGO_BUILD_JOBS=1 + --threads=1 so binaries
# are bit-for-bit reproducible across Ubuntu 24.04 CI runners and local hosts.
set -euo pipefail
cd "$(dirname "$0")/.."
OUT="${1:-kernel/src/pc}"
TC="${RUSTUP_TOOLCHAIN:-1.97.1}"
export RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
mkdir -p "$OUT"
case "$OUT" in
    /*) ;;
    *) OUT="$PWD/$OUT" ;;
esac
rustup target add x86_64-unknown-none --toolchain "$TC" > /dev/null 2>&1 || true
rustup component add rust-src --toolchain "$TC" > /dev/null 2>&1 || true
SYSROOT="$(rustc +"$TC" --print sysroot)"
HOST_TUPLE="$(rustc +"$TC" -vV | sed -n 's/^host: //p')"
RUST_COMMIT="$(rustc +"$TC" -vV | awk '/^commit-hash:/{print $2}')"
OC="$SYSROOT/lib/rustlib/$HOST_TUPLE/bin/llvm-objcopy"
[ -x "$OC" ] || OC="$OC.exe"
# The same bytes on every machine: build inside a canonical /tmp path with single-threaded codegen/link so Cargo's
# -C metadata path hashes and lld's merged .rodata order are identical across hosts. --apply-dynamic-relocs fills
# the GOT at link time (it only loads at USER_BASE).
ROOT="$PWD"
CANON="/tmp/dira-canon"
if command -v flock > /dev/null 2>&1; then
    exec 9>/tmp/dira-canon.lock
    flock 9
fi
rm -rf "$CANON"
mkdir -p "$CANON/.cargo" "$CANON/userland/dira" "$CANON/kernel/src/dira" "$CANON/home"
trap 'rm -rf "$CANON"' EXIT
cp "$ROOT/.cargo/config.toml" "$CANON/.cargo/config.toml"
if [ -d "$ROOT/vendor" ]; then
    cp -a "$ROOT/vendor" "$CANON/vendor"
fi
(cd "$ROOT/userland/dira" && tar --exclude=target -cf - .) | (cd "$CANON/userland/dira" && tar -xf -)
for f in url.rs http.rs html.rs style.rs layout.rs img.rs cookie.rs svg.rs js.rs; do
    cp "$ROOT/kernel/src/dira/$f" "$CANON/kernel/src/dira/$f"
done
LOCK_FLAG=""
[ -f "$CANON/userland/dira/Cargo.lock" ] && LOCK_FLAG="--locked"
SOFT_CFGS="--cfg aes_force_soft --cfg polyval_force_soft --cfg poly1305_force_soft --cfg chacha20_force_soft --cfg curve25519_dalek_backend=\"serial\""
CANON_REAL="$(cd "$CANON" && pwd -P)"
SYSROOT_REAL="$(cd "$SYSROOT" && pwd -P)"
EXTRA_REMAP=""
if [ "$CANON_REAL" != "$CANON" ]; then
    EXTRA_REMAP="$EXTRA_REMAP --remap-path-prefix=$CANON_REAL/home=~ --remap-path-prefix=$CANON_REAL=."
fi
if [ "$SYSROOT_REAL" != "$SYSROOT" ]; then
    EXTRA_REMAP="$EXTRA_REMAP --remap-path-prefix=$SYSROOT_REAL/lib/rustlib/src/rust=/rustc"
fi
(
    cd "$CANON/userland/dira"
    HOME="$CANON/home" \
    CARGO_BUILD_JOBS=1 \
    CARGO_TARGET_DIR="$CANON/target" \
    RUSTFLAGS="$SOFT_CFGS -C link-arg=--apply-dynamic-relocs -C link-arg=--threads=1 --remap-path-prefix=$CANON/home=~ --remap-path-prefix=$CANON=. --remap-path-prefix=$SYSROOT/lib/rustlib/src/rust=/rustc --remap-path-prefix=/rustc/$RUST_COMMIT=/rustc$EXTRA_REMAP" \
        cargo +"$TC" build $LOCK_FLAG --target x86_64-unknown-none -q
)
ELF="$CANON/target/x86_64-unknown-none/debug/dira"
"$OC" -O binary "$ELF" "$OUT/dira-x86_64.bin"
BYTES="$(wc -c < "$OUT/dira-x86_64.bin" | tr -d ' ')"
HASH="$(sha256sum "$OUT/dira-x86_64.bin" | cut -d' ' -f1)"
SRC="$(cat userland/dira/Cargo.toml userland/dira/Cargo.lock userland/dira/build.rs userland/dira/linker-x86_64.ld userland/dira/src/main.rs userland/dira/src/heap.rs userland/dira/src/tls.rs \
    kernel/src/dira/url.rs kernel/src/dira/http.rs kernel/src/dira/html.rs kernel/src/dira/style.rs kernel/src/dira/layout.rs kernel/src/dira/img.rs kernel/src/dira/cookie.rs kernel/src/dira/svg.rs kernel/src/dira/js.rs | sha256sum | cut -d' ' -f1)"
RUSTC="$(rustc +"$TC" -V)"
{
    echo "// Written by scripts/build-dira.sh: do not edit. Suite dira-bin rebuilds the program and compares."
    echo "/// SHA-256 of dira-x86_64.bin; the kernel starts no other bytes."
    printf 'pub const DIRA_SHA256: [u8; 32] = ['
    for i in $(seq 0 2 62); do printf '0x%s,' "${HASH:$i:2}"; done
    echo '];'
    echo "/// The program's size in bytes."
    echo "pub const DIRA_BYTES: usize = $BYTES;"
    echo "/// SHA-256 of the source it was built from (userland/dira and the eight parsers in kernel/src/dira)."
    echo "pub const DIRA_SOURCE: &str = \"$SRC\";"
    echo "/// The toolchain that built it."
    echo "pub const DIRA_TOOLCHAIN: &str = \"$RUSTC\";"
} > "$OUT/dira_bin.rs"
echo "dira: $BYTES bytes, sha256 $HASH, source $SRC, $RUSTC -> $OUT"
if LC_ALL=C grep -qaE '/home/|/Users/|/tmp/dira-canon' "$OUT/dira-x86_64.bin"; then
    echo "dira: embedded host path found in $OUT/dira-x86_64.bin"
    exit 1
fi
[ "$BYTES" -lt $((1024 * 1024)) ] || { echo "dira: the program is past its 1 MiB code cap ($BYTES bytes)"; exit 1; }
