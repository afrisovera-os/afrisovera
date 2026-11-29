#!/usr/bin/env bash
# afri-pe (Daraja stage W0, AFR-0001 7.8): the clean-room PE32+ reader of the Daraja Windows bridge, on the host.
# `cargo test` in userland/afri-pe: validates PE32+ headers, DYNAMIC_BASE, W^X, section isolation, DIR64 relocations,
# Import Directory / IAT bounds, ordinal refusal, and 200,000 random mutations without panics.
#   scripts/afri-pe-test.sh
set -uo pipefail
cd "$(dirname "$0")/../userland/afri-pe"
HOST="$(rustc -vV | sed -n 's/^host: //p')"
out="$(cargo test --offline --target "$HOST" 2>&1)"; rc=$?
printf '%s\n' "$out" | grep -E '^test |test result:' | sed 's/^/  | /'
if [ $rc -eq 0 ] && grep -qE '^test result: ok\. 4 passed; 0 failed' <<< "$out"; then
    echo "AFRI-PE TEST PASSED"; exit 0
fi
printf '%s\n' "$out" | tail -30
echo "AFRI-PE TEST FAILED"; exit 1
