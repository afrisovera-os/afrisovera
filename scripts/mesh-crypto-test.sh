#!/usr/bin/env bash
# AFR-0009 mesh-crypto host suite and ADR 0007 mesh confinement check:
#   1. Confinement selftest (planted Rust and Cargo.toml violations must fail).
#   2. Confinement on the live repo: only kernel/src/mesh/ names mesh_crypto, mesh_noise, or mesh_hpke
#      (and only kernel/src/mesh/ plus userland/dira/src/tls.rs name the raw mesh crates); no other
#      workspace manifest depends on mesh_* or raw mesh crates, and mesh-hpke enables sha2/force-soft on UEFI.
#   3. Host tests (`cargo test` of mesh-crypto): derivation + wire-format layer checked against
#      docs/spec/vectors/afr0009_vectors.py plus RFC 5869 / FIPS known-answers.
#   scripts/mesh-crypto-test.sh              # everything
#   scripts/mesh-crypto-test.sh --selftest   # confinement selftest only
set -uo pipefail
trap 'rc=$?; [ $rc -eq 0 ] || echo "MESH-CRYPTO TEST FAILED (exit $rc)"' EXIT
cd "$(dirname "$0")/.."

MESH_MOD_RE='\b(mesh_crypto|mesh_noise|mesh_hpke)::|extern crate (mesh_crypto|mesh_noise|mesh_hpke)\b|\buse (mesh_crypto|mesh_noise|mesh_hpke)\b'
RAW_CRATE_RE='\b(x25519_dalek|ed25519_dalek|chacha20poly1305|curve25519_dalek|poly1305|chacha20|sha2)::|extern crate (x25519_dalek|ed25519_dalek|chacha20poly1305|curve25519_dalek|poly1305|chacha20|sha2)\b|\buse (x25519_dalek|ed25519_dalek|chacha20poly1305|curve25519_dalek|poly1305|chacha20|sha2)\b'
MANIFEST_MESH_RE='^\s*(mesh-crypto|mesh-noise|mesh-hpke)\s*='
MANIFEST_RAW_RE='^\s*(ed25519-dalek|x25519-dalek|chacha20poly1305|curve25519-dalek|poly1305|chacha20|sha2)\s*='

confined() { # confined <root> -> prints every violation, returns 1 if any
    local root="$1" bad=0 hits
    # Only kernel/src/mesh/ and ring-3 userland/afri-relay/ (ADR 0007 amendment) may name mesh_crypto, mesh_noise, or mesh_hpke.
    hits="$(cd "$root" && grep -rHnE --include='*.rs' "$MESH_MOD_RE" kernel userland tools 2> /dev/null \
            | grep -vE '^(kernel/src/mesh/|userland/afri-relay/src/)')"
    if [ -n "$hits" ]; then
        echo "  names mesh_crypto/mesh_noise/mesh_hpke outside kernel/src/mesh/ or userland/afri-relay/src/:"
        echo "$hits" | sed 's/^/    /'
        bad=1
    fi
    # Raw mesh crates may not be imported in kernel/, userland/ (except Dira M2, AfriHost SC-8b, and AfriMail SC-8c ring-3 TLS/DKIM/auth), or tools/.
    hits="$(cd "$root" && grep -rHnE --include='*.rs' "$RAW_CRATE_RE" kernel userland tools 2> /dev/null \
            | grep -vE '^userland/(dira/src/tls|afri-httpd/src/tls_srv|afri-mail/src/(tls_srv|dkim|auth))\.rs:')"
    if [ -n "$hits" ]; then
        echo "  names raw mesh crypto crates outside userland/dira/src/tls.rs, userland/afri-httpd/src/tls_srv.rs, or userland/afri-mail/src/{tls_srv,dkim,auth}.rs:"
        echo "$hits" | sed 's/^/    /'
        bad=1
    fi
    # Manifests: only kernel/, mesh-noise/, mesh-hpke/, mesh-link/, userland/afri-relay/ (and excluded fuzz-host) may depend on mesh-*.
    hits="$(cd "$root" && find . -name Cargo.toml -not -path './vendor/*' -not -path './target/*' -not -path './.claude/*' \
            -not -path './build/*' -not -path './fuzz-host/Cargo.toml' -not -path './fuzz-host/fuzz/Cargo.toml' \
            -not -path './kernel/Cargo.toml' -not -path './mesh-noise/Cargo.toml' \
            -not -path './mesh-hpke/Cargo.toml' -not -path './mesh-link/Cargo.toml' \
            -not -path './userland/afri-relay/Cargo.toml' -print0 2> /dev/null \
            | xargs -0 grep -HnE "$MANIFEST_MESH_RE" 2> /dev/null)"
    if [ -n "$hits" ]; then
        echo "  a manifest outside kernel/, mesh-*, and userland/afri-relay/ depends on mesh-crypto/mesh-noise/mesh-hpke:"
        echo "$hits" | sed 's/^/    /'
        bad=1
    fi
    # Manifests: raw mesh crypto crates (and sha2) are confined to mesh-noise/, mesh-hpke/, host-only drbg-host/, and ring-3 userland/dira/, userland/afri-httpd/, and userland/afri-mail/.
    hits="$(cd "$root" && find . -name Cargo.toml -not -path './vendor/*' -not -path './target/*' -not -path './.claude/*' \
            -not -path './build/*' -not -path './fuzz-host/Cargo.toml' -not -path './fuzz-host/fuzz/Cargo.toml' \
            -not -path './mesh-noise/Cargo.toml' -not -path './mesh-hpke/Cargo.toml' \
            -not -path './drbg-host/Cargo.toml' -not -path './userland/dira/Cargo.toml' \
            -not -path './userland/afri-httpd/Cargo.toml' -not -path './userland/afri-mail/Cargo.toml' -print0 2> /dev/null \
            | xargs -0 grep -HnE "$MANIFEST_RAW_RE" 2> /dev/null)"
    if [ -n "$hits" ]; then
        echo "  a manifest outside mesh-noise/, mesh-hpke/, drbg-host/, userland/dira/, userland/afri-httpd/, and userland/afri-mail/ depends on raw mesh crates:"
        echo "$hits" | sed 's/^/    /'
        bad=1
    fi
    # mesh-hpke must enable sha2 force-soft for target_os = "uefi" (so ed25519-dalek never pulls sha2::x86 SIMD/cpuid).
    if [ -f "$root/mesh-hpke/Cargo.toml" ]; then
        if ! grep -qE "target\.'cfg\(target_os = \"uefi\"\)'\.dependencies" "$root/mesh-hpke/Cargo.toml" || \
           ! grep -qE '^sha2\s*=.*force-soft' "$root/mesh-hpke/Cargo.toml"; then
            echo "  mesh-hpke/Cargo.toml lacks sha2 force-soft under [target.'cfg(target_os = \"uefi\")'.dependencies]"
            bad=1
        fi
    fi
    return $bad
}

selftest() {
    local d bad=0
    d="$(mktemp -d)"
    mkdir -p "$d/kernel/src/mesh" "$d/kernel/src/pc" "$d/userland/dira/src" "$d/userland/afri-httpd/src" "$d/userland/afri-mail/src" "$d/userland/afri-mail-proto/src" "$d/userland/afri-relay/src" "$d/userland/other" "$d/tools" \
             "$d/mesh-noise" "$d/mesh-hpke" "$d/mesh-link" "$d/drbg-host"
    echo 'use mesh_noise::Handshake;' > "$d/kernel/src/mesh/mod.rs"
    echo 'use mesh_noise::Handshake;' > "$d/userland/afri-relay/src/main.rs"
    echo 'use sha2::Digest;' > "$d/userland/dira/src/tls.rs"
    echo 'use ed25519_dalek::SigningKey;' > "$d/userland/afri-httpd/src/tls_srv.rs"
    echo 'use ed25519_dalek::SigningKey;' > "$d/userland/afri-mail/src/tls_srv.rs"
    echo 'use sha2::Sha256;' > "$d/userland/afri-mail/src/dkim.rs"
    echo 'use sha2::Sha256;' > "$d/userland/afri-mail/src/auth.rs"
    printf '[dependencies]\nmesh-noise = { path = "../../mesh-noise" }\n' > "$d/userland/afri-relay/Cargo.toml"
    printf '[dependencies]\nrustls = "=0.23.46"\ned25519-dalek = "=2.1.1"\n' > "$d/userland/afri-httpd/Cargo.toml"
    printf '[dependencies]\nrustls = "=0.23.46"\ned25519-dalek = "=2.1.1"\n' > "$d/userland/afri-mail/Cargo.toml"
    printf '[dependencies]\nmesh-crypto = { path = "../mesh-crypto" }\nmesh-noise = { path = "../mesh-noise" }\nmesh-hpke = { path = "../mesh-hpke" }\n' > "$d/kernel/Cargo.toml"
    printf '[dependencies]\nx25519-dalek = "=2.0.1"\n' > "$d/mesh-noise/Cargo.toml"
    printf '[target.\x27cfg(target_os = "uefi")\x27.dependencies]\nsha2 = { version = "=0.10.9", default-features = false, features = ["force-soft"] }\n' > "$d/mesh-hpke/Cargo.toml"
    if confined "$d" > /dev/null; then echo "  ok   confinement: allowed files and UEFI sha2 force-soft pass"; else echo "  FAIL confinement: allowed setup flagged"; bad=1; fi

    echo 'use mesh_noise::Handshake;' > "$d/userland/other/sneak_mesh.rs"
    if confined "$d" > /dev/null; then echo "  FAIL confinement: mesh_noise in userland/other/sneak_mesh.rs not flagged"; bad=1; else echo "  ok   confinement: planted userland mesh_noise use flagged"; fi
    rm "$d/userland/other/sneak_mesh.rs"

    echo 'use mesh_hpke::bundle_open;' > "$d/kernel/src/pc/sneak.rs"
    if confined "$d" > /dev/null; then echo "  FAIL confinement: mesh_hpke in pc/sneak.rs not flagged"; bad=1; else echo "  ok   confinement: planted kernel/src/pc mesh_hpke use flagged"; fi
    rm "$d/kernel/src/pc/sneak.rs"

    echo 'use x25519_dalek::PublicKey;' > "$d/kernel/src/mesh/sneak.rs"
    if confined "$d" > /dev/null; then echo "  FAIL confinement: raw x25519_dalek in mesh/sneak.rs not flagged"; bad=1; else echo "  ok   confinement: planted raw x25519_dalek import flagged"; fi
    rm "$d/kernel/src/mesh/sneak.rs"

    echo 'use ed25519_dalek::SigningKey;' > "$d/userland/other/sneak.rs"
    if confined "$d" > /dev/null; then echo "  FAIL confinement: ed25519_dalek in userland/other/sneak.rs not flagged"; bad=1; else echo "  ok   confinement: planted userland ed25519_dalek import flagged"; fi
    rm "$d/userland/other/sneak.rs"

    echo 'use sha2::Digest;' > "$d/userland/afri-httpd/src/other.rs"
    if confined "$d" > /dev/null; then echo "  FAIL confinement: sha2 in userland/afri-httpd/src/other.rs not flagged"; bad=1; else echo "  ok   confinement: planted afri-httpd non-tls_srv sha2 import flagged"; fi
    rm "$d/userland/afri-httpd/src/other.rs"

    echo 'use sha2::Digest;' > "$d/userland/afri-mail/src/main.rs"
    if confined "$d" > /dev/null; then echo "  FAIL confinement: sha2 in userland/afri-mail/src/main.rs not flagged"; bad=1; else echo "  ok   confinement: planted afri-mail non-tls_srv/dkim/auth sha2 import flagged"; fi
    rm "$d/userland/afri-mail/src/main.rs"

    echo 'use ed25519_dalek::SigningKey;' > "$d/userland/afri-mail-proto/src/lib.rs"
    if confined "$d" > /dev/null; then echo "  FAIL confinement: ed25519_dalek in afri-mail-proto not flagged"; bad=1; else echo "  ok   confinement: planted afri-mail-proto ed25519_dalek import flagged"; fi
    rm "$d/userland/afri-mail-proto/src/lib.rs"

    mkdir -p "$d/userland/app"; printf '[dependencies]\nsha2 = "=0.10.9"\n' > "$d/userland/app/Cargo.toml"
    if confined "$d" > /dev/null; then echo "  FAIL confinement: planted sha2 manifest dep not flagged"; bad=1; else echo "  ok   confinement: planted sha2 manifest dep flagged"; fi
    rm -rf "$d/userland/app"

    printf '[dependencies]\nsha2 = "=0.10.9"\n' > "$d/mesh-hpke/Cargo.toml"
    if confined "$d" > /dev/null; then echo "  FAIL confinement: sha2 without UEFI force-soft not flagged"; bad=1; else echo "  ok   confinement: sha2 without UEFI force-soft flagged"; fi

    rm -rf "$d"
    return $bad
}

echo "  --- confinement selftest ---"
selftest || exit 1
[ "${1:-}" = "--selftest" ] && { echo "MESH-CRYPTO SELFTEST ONLY; no measurement taken"; trap - EXIT; exit 0; }

echo "  --- confinement (ADR 0007: only kernel/src/mesh/ and UEFI sha2 force-soft) ---"
confined . || exit 1
echo "  confined: only kernel/src/mesh/ names mesh_*; only mesh-noise/ and mesh-hpke/ carry kernel mesh primitives"

HOST=$(rustc -vV | sed -n 's/host: //p')
echo "mesh-crypto-test: host triple ${HOST}"
cargo test --manifest-path mesh-crypto/Cargo.toml --target "${HOST}" "$@"
trap - EXIT
echo "MESH-CRYPTO TEST PASSED"
