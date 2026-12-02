#!/usr/bin/env bash
# daraja-mac (Daraja stage M1, AFR-0001 7.11): the clean-room macOS bridge's host unit tests.
#   scripts/daraja-mac-test.sh
set -uo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT/userland/daraja-mac"
HOST="$(rustc -vV | sed -n 's/^host: //p')"
out="$(cargo test --offline --target "$HOST" 2>&1)"; rc=$?
printf '%s\n' "$out" | grep -E '^test |test result:' | sed 's/^/  | /'
if [ $rc -eq 0 ] && grep -qE '^test result: ok\. 4 passed; 0 failed' <<< "$out"; then
    echo "DARAJA-MAC TEST PASSED"
    exit 0
fi
printf '%s\n' "$out" | tail -30
echo "DARAJA-MAC TEST FAILED"
exit 1
