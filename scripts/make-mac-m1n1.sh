#!/usr/bin/env bash
# Package an Apple Silicon (`board-m1`) ARM64 Image payload + plain-English instructions
# for external USB / m1n1 tethered boot without touching internal disk0 or NVRAM.
set -uo pipefail

cd "$(dirname "$0")/.."
OUT_DIR="${1:-build/mac-m1}"
ELF="target/aarch64-unknown-none/release/mansa-kernel"
IMG="$OUT_DIR/mansa-m1.Image"
ZIP="$OUT_DIR/afrisovera-mac-m1.zip"
README="$OUT_DIR/README-MAC.txt"

mkdir -p "$OUT_DIR"

echo "Building AfriSovera kernel (board-m1 release)..."
cargo build -p mansa-kernel --release --no-default-features --features board-m1 \
    || { echo "M1 PACKAGE FAILED (cargo build)"; exit 1; }

OC="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/llvm-objcopy"
rm -f "$IMG" "$ZIP" "$README"
"$OC" -O binary "$ELF" "$IMG" \
    || { echo "M1 PACKAGE FAILED (llvm-objcopy)"; exit 1; }

PY=python3
command -v "$PY" >/dev/null 2>&1 || PY=python

"$PY" - "$IMG" <<'PY' || { echo "M1 PACKAGE FAILED (ARM64 Image header verify)"; exit 1; }
import struct, sys
data = open(sys.argv[1], "rb").read(64)
if len(data) < 64:
    print("Image smaller than 64 bytes")
    sys.exit(1)
code0, _, text_off, img_sz, flags, _, _, _, magic, _ = struct.unpack("<IIQQQQQQII", data[:64])
if magic != 0x644D5241:
    print(f"Bad ARM64 Image magic: {magic:#x} (expected 0x644d5241)")
    sys.exit(1)
if (flags & 0x0A) != 0x0A:
    print(f"Bad ARM64 Image flags: {flags:#x} (expected relocatable 4K LE 0x0a)")
    sys.exit(1)
print(f"Verified ARM64 Image header: magic=0x{magic:08x}, flags=0x{flags:x}, image_size={img_sz} bytes")
PY

cat > "$README" <<'EOF'
AfriSovera OS for Apple Silicon Mac (m1n1 Tethered / External Boot Package)

SAFETY FIRST:
This package does NOT touch internal disk0, macOS, RecoveryOS, or NVRAM.
Do not install anything to the internal Mac drive or clear NVRAM.

Contents:
1. mansa-m1.Image   Relocatable ARM64 m1n1 kernel payload (LE, 4K pages).

Manual tethered boot via Asahi m1n1 proxyclient (run from a second Mac or Linux host):
1. Boot the target Apple Silicon Mac into your existing Asahi m1n1 USB tether environment
   on an external USB volume or live Asahi m1n1 proxy mode.
2. Point m1n1 proxyclient's chainloader at mansa-m1.Image and the Mac's ADT-derived FDT:
     python3 proxyclient/m1n1/run_guest_kernel.py mansa-m1.Image
3. Observe early serial output over m1n1 USB UART (`apple,s5l-uart`) and Retina
   SimpleFB display console (`simple-framebuffer`).
EOF

"$PY" - "$ZIP" "$IMG" "$README" <<'PY' || { echo "M1 PACKAGE FAILED (zip creation)"; exit 1; }
import os, sys, zipfile
zpath, img, readme = sys.argv[1], sys.argv[2], sys.argv[3]
with zipfile.ZipFile(zpath, "w", compression=zipfile.ZIP_DEFLATED) as zf:
    zf.write(img, os.path.basename(img))
    zf.write(readme, os.path.basename(readme))
print(f"Packaged {zpath} ({os.path.getsize(zpath)} bytes)")
PY

echo "M1 PACKAGE PASSED ($ZIP)"
