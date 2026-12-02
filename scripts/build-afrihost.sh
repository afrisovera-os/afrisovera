#!/usr/bin/env bash
# Build AfriHost SC-8a/SC-8b ring-3 userland daemons (userland/afri-httpd and userland/afri-dns)
# and emit flat binaries into kernel/src/pc/ (or $1). Zero host paths embedded; deterministic across hosts.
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
OC="$(rustc +"$TC" --print sysroot)/lib/rustlib/$(rustc +"$TC" -vV | sed -n 's/^host: //p')/bin/llvm-objcopy"
[ -x "$OC" ] || OC="$OC.exe"
SYSROOT="$(rustc +"$TC" --print sysroot)"
RUST_COMMIT="$(rustc +"$TC" -vV | awk '/^commit-hash:/{print $2}')"
ROOT="$PWD"

# Build inside a canonical /tmp path with single-threaded codegen/link so Cargo's -C metadata
# path hashes and lld's merged .rodata order are identical across the cloud runner, GitHub Actions, and local hosts.
CANON="/tmp/afrihost-canon"
if command -v flock > /dev/null 2>&1; then
    exec 9>/tmp/afrihost-canon.lock
    flock 9
fi
rm -rf "$CANON"
mkdir -p "$CANON/.cargo" "$CANON/userland" "$CANON/home"
trap 'rm -rf "$CANON"' EXIT
cp "$ROOT/.cargo/config.toml" "$CANON/.cargo/config.toml"
cp -a "$ROOT/vendor" "$CANON/vendor"
for d in mesh-crypto mesh-noise; do
    mkdir -p "$CANON/$d"
    (cd "$ROOT/$d" && tar --exclude=target -cf - .) | (cd "$CANON/$d" && tar -xf -)
done
for d in afri-httpd afri-httpd-proto afri-drive-proto afri-dns afri-dns-proto afri-relay afri-sni-proto afri-mail afri-mail-proto afri-sync afri-sync-proto afri-pair afri-pair-proto afri-ai-cluster afri-ai-cluster-proto; do
    mkdir -p "$CANON/userland/$d"
    (cd "$ROOT/userland/$d" && tar --exclude=target -cf - .) | (cd "$CANON/userland/$d" && tar -xf -)
done

SOFT_CFGS="--cfg aes_force_soft --cfg polyval_force_soft --cfg poly1305_force_soft --cfg chacha20_force_soft --cfg curve25519_dalek_backend=\"serial\""

for app in afri-httpd afri-dns afri-relay afri-mail afri-sync afri-pair afri-ai-cluster; do
    TDIR="$CANON/target/$app"
    LOCK_FLAG=""
    [ -f "$CANON/userland/$app/Cargo.lock" ] && LOCK_FLAG="--locked"
    (
        cd "$CANON/userland/$app"
        HOME="$CANON/home" \
        CARGO_BUILD_JOBS=1 \
        CARGO_TARGET_DIR="$TDIR" \
        RUSTFLAGS="$SOFT_CFGS -C link-arg=--apply-dynamic-relocs -C link-arg=--threads=1 --remap-path-prefix=$CANON/home=~ --remap-path-prefix=$CANON=. --remap-path-prefix=$SYSROOT/lib/rustlib/src/rust=/rustc --remap-path-prefix=/rustc/$RUST_COMMIT=/rustc" \
            cargo +"$TC" build --release $LOCK_FLAG --target x86_64-unknown-none -q
    )
    ELF="$TDIR/x86_64-unknown-none/release/$app"
    "$OC" -O binary "$ELF" "$OUT/$app-x86_64.bin"
    BYTES="$(wc -c < "$OUT/$app-x86_64.bin" | tr -d ' ')"
    HASH="$(sha256sum "$OUT/$app-x86_64.bin" | cut -d' ' -f1)"
    echo "$app: $BYTES bytes sha256=$HASH -> $OUT/$app-x86_64.bin"
    CAP_KIB=1024
    [ "$app" = afri-sync ] && CAP_KIB=384
    [ "$app" = afri-ai-cluster ] && CAP_KIB=384
    [ "$app" = afri-pair ] && CAP_KIB=256
    [ "$BYTES" -le $((CAP_KIB * 1024)) ] || { echo "$app exceeds $CAP_KIB KiB cap"; exit 1; }
done
