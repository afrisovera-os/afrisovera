#!/usr/bin/env bash
# daraja-win (Daraja stages W0 & W1a, AFR-0001 7.8): the clean-room Windows bridge's host unit tests.
# `cargo test` in userland/daraja-win: strict UTF-16LE path decoding, synchronous ReadFile EOF, LastErrorValue rules,
# CreateFileW dispositions & hTemplateFile validation, atomic 8 MiB DATA_CAP, STUB_DLL_RANGE RIP guard,
# ProcessHeap contiguous merging & OOM, VirtualAlloc/VirtualProtect W^X refusal, ENV_VA lookup, SetFilePointerEx,
# DeleteFileW, GetFileAttributesW, and msvcrt stdio/TLS.
#   scripts/daraja-win-test.sh
set -uo pipefail
cd "$(dirname "$0")/../userland/daraja-win"
HOST="$(rustc -vV | sed -n 's/^host: //p')"
out="$(cargo test --offline --target "$HOST" 2>&1)"; rc=$?
printf '%s\n' "$out" | grep -E '^test |test result:' | sed 's/^/  | /'
if [ $rc -eq 0 ] && grep -qE '^test result: ok\. 13 passed; 0 failed' <<< "$out"; then
    echo "DARAJA-WIN TEST PASSED"; exit 0
fi
printf '%s\n' "$out" | tail -30
echo "DARAJA-WIN TEST FAILED"; exit 1
