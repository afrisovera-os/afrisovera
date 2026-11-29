#!/usr/bin/env bash
# Build AfriSpot SC-11b ring-3 DHCPv4/RA daemon (userland/afri-dhcpd)
# and emit a flat binary into kernel/src/pc/ (or $1). Zero host paths embedded; deterministic across hosts.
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
# path hashes and lld's merged .rodata order are identical across independent build hosts.
CANON="/tmp/afrispot-canon"
if command -v flock > /dev/null 2>&1; then
    exec 9>/tmp/afrispot-canon.lock
    flock 9
fi
rm -rf "$CANON"
mkdir -p "$CANON/.cargo" "$CANON/userland" "$CANON/home"
trap 'rm -rf "$CANON"' EXIT
cp "$ROOT/.cargo/config.toml" "$CANON/.cargo/config.toml"
if [ -d "$ROOT/vendor" ]; then
    cp -a "$ROOT/vendor" "$CANON/vendor"
fi
for d in afri-dhcpd afri-dhcp-proto; do
    mkdir -p "$CANON/userland/$d"
    (cd "$ROOT/userland/$d" && tar --exclude=target -cf - .) | (cd "$CANON/userland/$d" && tar -xf -)
done

app="afri-dhcpd"
TDIR="$CANON/target/$app"
LOCK_FLAG=""
[ -f "$CANON/userland/$app/Cargo.lock" ] && LOCK_FLAG="--locked"
(
    cd "$CANON/userland/$app"
    HOME="$CANON/home" \
    CARGO_BUILD_JOBS=1 \
    CARGO_TARGET_DIR="$TDIR" \
    RUSTFLAGS="-C link-arg=--apply-dynamic-relocs -C link-arg=--threads=1 --remap-path-prefix=$CANON/home=~ --remap-path-prefix=$CANON=. --remap-path-prefix=$SYSROOT/lib/rustlib/src/rust=/rustc --remap-path-prefix=/rustc/$RUST_COMMIT=/rustc" \
        cargo +"$TC" build --release $LOCK_FLAG --target x86_64-unknown-none -q
)
ELF="$TDIR/x86_64-unknown-none/release/$app"
"$OC" -O binary "$ELF" "$OUT/$app-x86_64.bin"
BYTES="$(wc -c < "$OUT/$app-x86_64.bin" | tr -d ' ')"
HASH="$(sha256sum "$OUT/$app-x86_64.bin" | cut -d' ' -f1)"
echo "$app: $BYTES bytes sha256=$HASH -> $OUT/$app-x86_64.bin"
[ "$BYTES" -le $((1024 * 1024)) ] || { echo "$app exceeds 1024 KiB cap"; exit 1; }
