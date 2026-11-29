#!/usr/bin/env bash
# Wave 9 Slice W9-1 (B1) on the PC kernel (`mansa-pc.efi` via `scripts/lib/pc-arch` shim).
set -uo pipefail
cd "$(dirname "$0")/.."

if [ "${1:-}" = "--selftest" ]; then
    exec bash scripts/b1-weights-test.sh --selftest
fi

command -v qemu-system-x86_64 > /dev/null || for d in "/c/Program Files/qemu" /usr/local/bin /usr/bin; do
    { [ -x "$d/qemu-system-x86_64" ] || [ -x "$d/qemu-system-x86_64.exe" ]; } && { PATH="$d:$PATH"; break; }
done
command -v qemu-system-x86_64 > /dev/null || { echo "PC-B1-WEIGHTS TEST FAILED (qemu-system-x86_64 not on PATH)"; exit 1; }

export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
case ":$PATH:" in
    *":$PWD/scripts/lib/pc-arch:"*) ;;
    *) PATH="$PWD/scripts/lib/pc-arch:$PATH" ;;
esac
export PATH
exec bash scripts/b1-weights-test.sh "$@"
