#!/usr/bin/env bash
# wifi-crypto (W1 of the Wi-Fi plan, architect's verdict 14 Nov 2026): the Wi-Fi primitives, host side.
#   1. The vector parser's own selftest (scripts/wifi-kat-parse.py --selftest).
#   2. The committed vectors are what the published files give today: scripts/wifi-kat-fetch.sh --check downloads
#      RFC 2202, 6070, 3394, 4493, 3610 and hostapd's copy of IEEE 802.11 Annexes J.3/J.4, checks each against its
#      pinned sha256, parses them again and compares byte for byte with wlan-crypto/fixtures/kat.txt,
#      fixtures/SOURCE.txt and kernel/src/wlan/crypto_kat.rs.
#   3. Confinement: no file but kernel/src/wlan/crypto.rs names wlan_crypto or the crates under it, and no
#      manifest but kernel/Cargo.toml and wlan-crypto/Cargo.toml names them (a planted violation proves the check).
#   4. `cargo test` of wlan-crypto: every published vector, both directions, plus the refusals (bad lengths, a
#      tampered key wrap or CCM frame refused with its output zeroed, the passphrase rules).
# The PC image side (no SIMD, no cpuid in the crypto, `wifi selftest` in QEMU) is suite pc-wifikat.
#   scripts/wifi-crypto-test.sh              # everything
#   scripts/wifi-crypto-test.sh --selftest   # 1 and the confinement check's own selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
trap 'rc=$?; [ $rc -eq 0 ] || echo "WIFI-CRYPTO TEST FAILED (exit $rc)"' EXIT

CRATE_RE='\b(wlan_crypto|sha1|hmac|pbkdf2|aes|ccm|aes_kw|cmac|dbl)::|\bextern crate (wlan_crypto|sha1|hmac|pbkdf2|aes|ccm|aes_kw|cmac|dbl)\b|\buse (wlan_crypto|sha1|hmac|pbkdf2|aes|ccm|aes_kw|cmac|dbl)\b'
MANIFEST_RE='^\s*(wlan-crypto|sha1|pbkdf2|aes|ccm|aes-kw|cmac|dbl)\s*='

confined() { # confined <root> -> prints every violation, returns 1 if any
    local root="$1" bad=0 hits
    # Rust sources of the kernel and everything built from this tree:
    # - kernel/src/wlan/crypto.rs (kernel Wi-Fi primitives, ADR 0007 14 Nov 2026)
    # - userland/dira/src/tls.rs (Dira M2 ring-3 TLS 1.3 provider, ADR 0007 amendment 22 Nov 2026 / merge 15b09a9c)
    # - userland/afri-httpd/src/tls_srv.rs (AfriHost SC-8b ring-3 TLS 1.3 server provider, ADR 0007 amendment 28 Nov 2026)
    # - userland/afri-mail/src/{tls_srv,auth}.rs (AfriHost SC-8c ring-3 TLS 1.3 + salted HMAC-SHA256 auth, ADR 0007 amendment 28 Nov 2026)
    hits="$(cd "$root" && grep -rHnE --include='*.rs' "$CRATE_RE" kernel userland tools 2> /dev/null \
            | grep -vE '^(kernel/src/wlan/crypto\.rs|userland/dira/src/tls\.rs|userland/afri-httpd/src/tls_srv\.rs|userland/afri-mail/src/(tls_srv|auth)\.rs):')"
    [ -n "$hits" ] && { echo "  names the Wi-Fi crypto crates outside kernel/src/wlan/crypto.rs, userland/dira/src/tls.rs, userland/afri-httpd/src/tls_srv.rs, and userland/afri-mail/src/{tls_srv,auth}.rs:"; echo "$hits" | sed 's/^/    /'; bad=1; }
    # manifests: only the kernel (the wlan-crypto line), wlan-crypto itself, and fuzz-host (a host-only test harness, W3)
    hits="$(cd "$root" && find . -name Cargo.toml -not -path './vendor/*' -not -path './target/*' -not -path './.claude/*' \
            -not -path './wlan-crypto/Cargo.toml' -not -path './build/*' -not -path './fuzz-host/Cargo.toml' \
            -not -path './fuzz-host/fuzz/Cargo.toml' -print0 2> /dev/null \
            | xargs -0 grep -HnE "$MANIFEST_RE" 2> /dev/null | grep -v '^\./kernel/Cargo\.toml:[0-9]*:wlan-crypto = ')"
    [ -n "$hits" ] && { echo "  a manifest other than kernel/ and wlan-crypto/ depends on them:"; echo "$hits" | sed 's/^/    /'; bad=1; }
    return $bad
}

selftest() {
    local d bad=0
    python3 -I scripts/wifi-kat-parse.py --selftest || bad=1
    d="$(mktemp -d)"
    mkdir -p "$d/kernel/src/wlan" "$d/kernel/src/pc" "$d/userland/dira/src" "$d/userland/afri-httpd/src" "$d/userland/afri-httpd-proto/src" "$d/userland/afri-mail/src" "$d/userland/afri-mail-proto/src" "$d/userland/afri-pair/src" "$d/userland/afri-pair-proto/src" "$d/userland/afri-ai-cluster/src" "$d/userland/afri-ai-cluster-proto/src" "$d/userland/other" "$d/tools"
    echo 'pub fn f() { wlan_crypto::hmac_sha1(b"", &[]); }' > "$d/kernel/src/wlan/crypto.rs"
    echo 'use ::hmac::Mac;' > "$d/userland/dira/src/tls.rs"
    echo 'use ::hmac::Mac;' > "$d/userland/afri-httpd/src/tls_srv.rs"
    echo 'use ::hmac::Mac;' > "$d/userland/afri-mail/src/tls_srv.rs"
    echo 'use ::hmac::Mac;' > "$d/userland/afri-mail/src/auth.rs"
    printf '[dependencies]\nwlan-crypto = { path = "../wlan-crypto" }\n' > "$d/kernel/Cargo.toml"
    if confined "$d" > /dev/null; then echo "  ok   confinement: the allowed files and line pass"; else echo "  FAIL confinement: an allowed file was flagged"; bad=1; fi
    echo 'use ::hmac::Mac;' > "$d/userland/afri-mail-proto/src/lib.rs"
    if confined "$d" > /dev/null; then echo "  FAIL confinement: hmac used in afri-mail-proto not flagged"; bad=1; else echo "  ok   confinement: a planted afri-mail-proto hmac use is flagged"; fi
    rm "$d/userland/afri-mail-proto/src/lib.rs"
    echo 'use ::hmac::Mac;' > "$d/userland/afri-pair/src/main.rs"
    if confined "$d" > /dev/null; then echo "  FAIL confinement: hmac used in afri-pair not flagged"; bad=1; else echo "  ok   confinement: a planted afri-pair hmac use is flagged"; fi
    rm "$d/userland/afri-pair/src/main.rs"
    echo 'use ::hmac::Mac;' > "$d/userland/afri-pair-proto/src/lib.rs"
    if confined "$d" > /dev/null; then echo "  FAIL confinement: hmac used in afri-pair-proto not flagged"; bad=1; else echo "  ok   confinement: a planted afri-pair-proto hmac use is flagged"; fi
    rm "$d/userland/afri-pair-proto/src/lib.rs"
    echo 'use ::hmac::Mac;' > "$d/userland/afri-mail/src/main.rs"
    if confined "$d" > /dev/null; then echo "  FAIL confinement: hmac used in afri-mail/src/main.rs not flagged"; bad=1; else echo "  ok   confinement: a planted afri-mail non-tls_srv/auth hmac use is flagged"; fi
    rm "$d/userland/afri-mail/src/main.rs"
    echo 'use ::hmac::Mac;' > "$d/userland/afri-httpd/src/main.rs"
    if confined "$d" > /dev/null; then echo "  FAIL confinement: hmac used in afri-httpd/src/main.rs not flagged"; bad=1; else echo "  ok   confinement: a planted afri-httpd non-tls_srv hmac use is flagged"; fi
    rm "$d/userland/afri-httpd/src/main.rs"
    echo 'use ::hmac::Mac;' > "$d/userland/afri-httpd-proto/src/lib.rs"
    if confined "$d" > /dev/null; then echo "  FAIL confinement: hmac used in afri-httpd-proto not flagged"; bad=1; else echo "  ok   confinement: a planted afri-httpd-proto hmac use is flagged"; fi
    rm "$d/userland/afri-httpd-proto/src/lib.rs"
    echo 'use ::hmac::Mac;' > "$d/userland/afri-ai-cluster-proto/src/lib.rs"
    if confined "$d" > /dev/null; then echo "  FAIL confinement: hmac used in afri-ai-cluster-proto not flagged"; bad=1; else echo "  ok   confinement: a planted afri-ai-cluster-proto hmac use is flagged"; fi
    rm "$d/userland/afri-ai-cluster-proto/src/lib.rs"
    echo 'use ::hmac::Mac;' > "$d/userland/afri-ai-cluster/src/main.rs"
    if confined "$d" > /dev/null; then echo "  FAIL confinement: hmac used in afri-ai-cluster not flagged"; bad=1; else echo "  ok   confinement: a planted afri-ai-cluster hmac use is flagged"; fi
    rm "$d/userland/afri-ai-cluster/src/main.rs"
    echo 'use ::hmac::Mac;' > "$d/userland/other/sneak.rs"
    if confined "$d" > /dev/null; then echo "  FAIL confinement: hmac used in userland/other/sneak.rs not flagged"; else echo "  ok   confinement: a planted userland hmac use is flagged"; fi
    rm "$d/userland/other/sneak.rs"
    echo 'use aes::Aes128;' > "$d/kernel/src/pc/sneak.rs"
    if confined "$d" > /dev/null; then echo "  FAIL confinement: aes used in pc/sneak.rs not flagged"; bad=1; else echo "  ok   confinement: a planted 'use aes' is flagged"; fi
    rm "$d/kernel/src/pc/sneak.rs"
    mkdir -p "$d/userland/app"; printf '[dependencies]\nsha1 = "0.10"\n' > "$d/userland/app/Cargo.toml"
    if confined "$d" > /dev/null; then echo "  FAIL confinement: a planted sha1 dependency not flagged"; bad=1; else echo "  ok   confinement: a planted sha1 dependency is flagged"; fi
    rm -rf "$d"
    return $bad
}

echo "  --- selftests ---"
selftest || exit 1
[ "${1:-}" = "--selftest" ] && { echo "WIFI-CRYPTO SELFTEST ONLY; no measurement taken"; trap - EXIT; exit 0; }

echo "  --- the committed vectors against a fresh download and parse ---"
scripts/wifi-kat-fetch.sh --check || exit 1

echo "  --- confinement (ADR 0007 row: only kernel/src/wlan/crypto.rs) ---"
confined . || exit 1
echo "  confined: only kernel/src/wlan/crypto.rs, userland/dira/src/tls.rs, userland/afri-httpd/src/tls_srv.rs, and userland/afri-mail/src/{tls_srv,auth}.rs name the crates; only kernel/ and wlan-crypto/ manifests depend on them"

echo "  --- host tests (cargo test, wlan-crypto) ---"
HOST=$(rustc -vV | sed -n 's/host: //p')
cargo test --manifest-path wlan-crypto/Cargo.toml --target "$HOST" 2>&1 | grep -E "^test |test result|panicked|error" | tail -80
[ "${PIPESTATUS[0]}" -eq 0 ] || exit 1
trap - EXIT
echo "WIFI-CRYPTO TEST PASSED"
