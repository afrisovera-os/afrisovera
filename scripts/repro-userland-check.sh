#!/usr/bin/env bash
# Cross-host bit-identical reproducibility check for all 9 committed ring-3 PC binaries:
#   afri-httpd-x86_64.bin, afri-dns-x86_64.bin, afri-relay-x86_64.bin, afri-mail-x86_64.bin, afri-sync-x86_64.bin, afri-pair-x86_64.bin, afri-ai-cluster-x86_64.bin (scripts/build-afrihost.sh)
#   afri-dhcpd-x86_64.bin (scripts/build-afrispot.sh)
#   dira-x86_64.bin + dira_bin.rs (scripts/dira-bin-test.sh; skip with --skip-dira on non-ubuntu-24.04 runners)
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY=python3; command -v python3 > /dev/null || PY=python

SKIP_DIRA=0
for a in "$@"; do
    case "$a" in
        --skip-dira) SKIP_DIRA=1 ;;
        *) echo "usage: scripts/repro-userland-check.sh [--skip-dira]" >&2; exit 2 ;;
    esac
done

W="$(mktemp -d "$T/repro-userland.XXXXXX")"
trap 'rm -rf "$W"' EXIT

echo "== repro-userland-check: rebuilding all ring-3 blobs into $W/bins =="
if ! bash scripts/build-afrihost.sh "$W/bins"; then
    echo "REPRO USERLAND CHECK FAILED (build-afrihost.sh)"
    exit 1
fi
if ! bash scripts/build-afrispot.sh "$W/bins"; then
    echo "REPRO USERLAND CHECK FAILED (build-afrispot.sh)"
    exit 1
fi

fail=0
for bin in afri-httpd-x86_64.bin afri-dns-x86_64.bin afri-relay-x86_64.bin afri-mail-x86_64.bin afri-sync-x86_64.bin afri-pair-x86_64.bin afri-ai-cluster-x86_64.bin afri-dhcpd-x86_64.bin; do
    if ! cmp -s "$W/bins/$bin" "kernel/src/pc/$bin"; then
        echo "  FAIL: kernel/src/pc/$bin differs from canonical rebuild"
        sha256sum "$W/bins/$bin" "kernel/src/pc/$bin" || true
        fail=1
    else
        sz="$(wc -c < "kernel/src/pc/$bin" | tr -d ' ')"
        echo "  OK cmp -s kernel/src/pc/$bin ($sz B, sha256=$(sha256sum "kernel/src/pc/$bin" | cut -d' ' -f1))"
        if [ "$bin" = afri-pair-x86_64.bin ] && [ "$sz" -gt $((256 * 1024)) ]; then
            echo "  FAIL: kernel/src/pc/$bin ($sz B) exceeds 256 KiB cap"
            fail=1
        fi
        if { [ "$bin" = afri-sync-x86_64.bin ] || [ "$bin" = afri-ai-cluster-x86_64.bin ]; } && [ "$sz" -gt $((384 * 1024)) ]; then
            echo "  FAIL: kernel/src/pc/$bin ($sz B) exceeds 384 KiB cap"
            fail=1
        fi
    fi
done

"$PY" - << 'PY' || fail=1
import pathlib, re, sys
bad = 0
pat = re.compile(rb"(?:/home/|/Users/|[A-Za-z]:[/\\]+Users[/\\]+|/tmp/afrihost-canon|/tmp/afrispot-canon)")
for name in ["afri-httpd-x86_64.bin", "afri-dns-x86_64.bin", "afri-relay-x86_64.bin", "afri-mail-x86_64.bin", "afri-sync-x86_64.bin", "afri-pair-x86_64.bin", "afri-ai-cluster-x86_64.bin", "afri-dhcpd-x86_64.bin", "dira-x86_64.bin"]:
    b = (pathlib.Path("kernel/src/pc") / name).read_bytes()
    hits = pat.findall(b)
    if hits:
        print(f"  FAIL: embedded host path in kernel/src/pc/{name}: {hits[:3]}")
        bad = 1
    else:
        print(f"  OK zero host paths in kernel/src/pc/{name}")
sys.exit(bad)
PY

if [ "$SKIP_DIRA" -eq 0 ]; then
    if ! bash scripts/dira-bin-test.sh; then
        fail=1
    fi
else
    echo "  SKIP dira-bin-test.sh (--skip-dira)"
fi

if [ "$fail" -eq 0 ]; then
    echo "REPRO USERLAND CHECK PASSED"
    exit 0
fi
echo "REPRO USERLAND CHECK FAILED"
exit 1
