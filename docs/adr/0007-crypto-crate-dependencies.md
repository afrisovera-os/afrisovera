# ADR 0007 - Third-party crates only for cryptographic primitives, pinned, vendored and audited

- **Status:** Accepted (points 1 and 2 in force since the mesh window, 10 Nov 2026; points 3 and 4 done by F2)
- **Date:** 2026-11-13 (written down after the fact: THIRD_PARTY.md has cited it since 10 Nov 2026)
- **Deciders:** chief architect, with the OS lead (mesh window, review follow-up F2)
- **Related:** `docs/policy/THIRD_PARTY.md` (the crate list and licences), ADR 0002 (Rust), ADR 0005 (Apache-2.0),
  AFR-0009 (mesh wire format), the F2 vendor audit (a private engineering record), ADR 0008 (the kernel's own DRBG)

## Context

Until the mesh window the kernel used no crates at all. The mesh needs X25519, Ed25519 and ChaCha20-Poly1305.
Writing these ourselves would be the riskiest code in the tree: constant-time arithmetic is easy to get subtly
wrong, and our own tests would not catch a timing leak. The dalek and RustCrypto crates are widely reviewed,
permissively licensed and work without the standard library.

Taking crates brings three new risks: a crate pulls in more than primitives, a version changes under us, and a
crate or its download is tampered with. This ADR sets the rules that keep those risks small.

## Decision

1. **Primitives only, mesh only.** The kernel depends on third-party crates only for cryptographic primitives,
   and only inside `kernel/src/mesh/` (through our own path crates `mesh-crypto`, `mesh-noise`, `mesh-hpke`). The
   protocol logic stays our own code: Noise state machine, HPKE key schedule, AFR-0009 framing. So do the netstack,
   the drivers and the hardened DRBG. The kernel never uses a crate's random number generator. Any new crate
   anywhere in the kernel needs the architect's verdict.
2. **Exact pins.** Direct crates use exact versions (`=x.y.z`) with `default-features = false`. Every workspace's
   `Cargo.lock` is committed and is the authoritative list, with checksums. THIRD_PARTY.md is the readable summary
   with licences, reconciled against the locks.
3. **Vendored.** Every crate of every workspace lives in `vendor/` with its own LICENSE files. `.cargo/config.toml`
   replaces crates.io with it, and CI builds with `CARGO_NET_OFFLINE=true`, so no build needs crates.io. A change
   to `vendor/**`, any `Cargo.lock` or `.cargo/config.toml` needs the architect's verdict before it merges.
4. **Audited.** `cargo audit` runs on every lockfile, together with a check that `vendor/` equals a fresh
   `cargo vendor --locked`. It runs by hand and on any push to master that changes a lockfile, manifest or
   `vendor/`. It has no schedule (the Actions-minutes ruling of 11 Nov 2026). A new advisory against an unchanged
   lock is seen at the next run. The review gate in point 3 is the real check; this run on master is a second
   check after the merge.
5. **Licences.** Only licences compatible with distributing the combined work under Apache-2.0 (ADR 0005): MIT,
   Apache-2.0, BSD, ISC, Zlib, Unicode, public domain or similar. No GPL, LGPL or MPL, and no unknown licence.
   Host-only crates count too, because `vendor/` is published with the source.

## Amendment: Wi-Fi primitives (14 Nov 2026, architect's verdict on WIFI_PLAN.md, Q1)

Point 1 gains a second place: the PC kernel's Wi-Fi.
- **Crates:** `sha1` =0.10.6, `hmac` =0.12.1, `pbkdf2` =0.12.2, `aes` =0.8.4, `ccm` =0.5.0, `aes-kw` =0.2.1,
  `cmac` =0.7.2 and `subtle` =2.6.1. Exact pins, no default features, through one path crate `wlan-crypto`, a
  dependency of the kernel under `[target.'cfg(target_arch = "x86_64")'.dependencies]`. One version per crate in
  the locks (`hmac` and `cipher` are the versions already there). Licences MIT/Apache-2.0 (`subtle` BSD-3-Clause).
- **Confined:** only `kernel/src/wlan/crypto.rs` names `wlan_crypto`, and nothing else in the kernel names the crates
  (suite `wifi-crypto`). The protocol logic (EAPOL, key hierarchy, handshakes, CCMP framing, nonces) is ours.
- **No SIMD and no CPU-feature paths in the PC kernel**, which saves no SIMD state: `aes` with `--cfg
  aes_force_soft` (`.cargo/config.toml`, `[target.x86_64-unknown-uefi]`; wlan-crypto refuses to build for UEFI
  without it), `sha1` with `force-soft`. Suite `pc-wifikat` disassembles the image and fails on any xmm, ymm or
  zmm register, AES-NI, SHA-NI or PCLMULQDQ instruction, and on `cpuid` in the Wi-Fi crypto's object code.
- **Known answers:** every vector parsed from the published files (RFC 2202, 6070, 3394, 4493, 3610; IEEE 802.11
  Annexes J.3 and J.4 through hostapd's tests), pinned by sha256 (`scripts/wifi-kat-fetch.sh`), never typed by hand.
  `wifi selftest` runs them in the kernel; Wi-Fi makes no key in a boot where they have not passed.
- **Not in this row:** `p256` for WPA3-SAE comes with its own plan (W9).

## Amendment: Ring-3 TLS 1.3 in AfriHost (28 Nov 2026, Wave 13 W13-3 SC-8b)

Ring-3 server TLS 1.3 termination in `userland/afri-httpd` (`src/tls_srv.rs`) reuses ONLY crates already vendored in
`vendor/` from `userland/dira/Cargo.lock` (`0` new crates added to `vendor/`):
- **Crates (exact pins, `default-features = false`):** `rustls` `=0.23.46`, `rustls-pki-types` `=1.16.0`, `aes-gcm`
  `=0.10.3`, `chacha20poly1305` `=0.10.1`, `hmac` `=0.12.1`, `sha2` `=0.10.9`, `x25519-dalek` `=2.0.1` (`zeroize`),
  `ed25519-dalek` `=2.1.1`, `p256` `=0.13.2` (`ecdsa`, `sha256`), `aead` `=0.5.2`, `rand_core` `=0.6.4`, and
  `zeroize` `=1.9.1`.
- **No `rsa` crate:** `userland/afri-httpd` omits `rsa` completely so `RUSTSEC-2023-0071` is unreachable; server TLS 1.3
  signing uses `Ed25519` and `ECDSA P-256` only, with private key bytes wiped via `zeroize` on reload or exit.
- **TLS 1.3 only, kernel entropy and clock only:** no TLS 1.2 support; randomness exclusively from `SYS_RANDOM_FILL`
  (`77`, fail-closed) and time exclusively from `SYS_TIME_NOW` (`78`, fail-closed if unset).
- **Confinement & build hygiene:** `scripts/mesh-crypto-test.sh` confines raw crypto crates strictly to
  `userland/dira/src/tls.rs` and `userland/afri-httpd/src/tls_srv.rs` (keeping `afri-httpd-proto`, `afri-drive-proto`,
  and all other userland crates crate-free). `scripts/build-afrihost.sh` builds with `--cfg aes_force_soft`,
  `--cfg polyval_force_soft`, `--cfg poly1305_force_soft`, `--cfg chacha20_force_soft`, and
  `--cfg curve25519_dalek_backend="serial"`, and `.github/workflows/audit.yml` runs `cargo audit` and
  `cargo vendor --locked` over `userland/afri-httpd/Cargo.lock`.

## Amendment: Ring-3 AfriRelay Mesh Confinement (28 Nov 2026, Wave 13D W13-4 AFR-0012)

Point 1 is extended from `kernel/src/mesh/` to ring-3 `userland/afri-relay` for `AFR-0012` `Noise KK` CGNAT-proof
domain tunnel termination and outbound connector mode:
- **Reuses existing path crates only (`0` new `vendor/` crates):** `userland/afri-relay` depends on `mesh-noise`,
  `mesh-crypto`, `afri-sni-proto` (`#![forbid(unsafe_code)]`, `0` external crates), and `zeroize = "=1.9.1"`, sharing the
  exact `=2.0.1` / `=0.10.1` / `=1.9.1` pins already in the root `Cargo.lock`.
- **Kernel DRBG only & key hygiene:** `userland/afri-relay` uses zero crate RNG, sourcing static/ephemeral X25519 keys
  exclusively from `SYS_RANDOM_FILL` (`77`, failing closed on `E_NOSOURCE`), zeroing session and ephemeral secrets on
  tunnel close or exit, and holding zero TLS leaf private keys.
- **Confinement & audit:** `scripts/mesh-crypto-test.sh` confines `mesh-noise` and `mesh-crypto` imports strictly to
  `kernel/src/mesh/` and `userland/afri-relay/` (plus `fuzz-host/`). `scripts/build-afrihost.sh` builds `afri-relay`
  with the same soft-crypto `RUSTFLAGS` inside `/tmp/afrihost-canon`, and `.github/workflows/audit.yml` checks
  `userland/afri-relay/Cargo.lock` with `cargo audit` and `cargo vendor --locked`.

## Amendment: Ring-3 AfriMail Sovereign Mail TLS 1.3 & Ed25519 DKIM (28 Nov 2026, Wave 14B W14-1 SC-8c)

Ring-3 SMTP/STARTTLS/SMTPS/IMAPS TLS 1.3 termination, RFC 8463 `ed25519-sha256` DKIM signing and verification, and
constant-time salted HMAC-SHA256 mailbox password verification in `userland/afri-mail` reuse ONLY crates already
vendored in `vendor/` from `userland/dira/Cargo.lock` and `userland/afri-httpd/Cargo.lock` (`0` new `vendor/` crates):
- **Crates (exact pins, `default-features = false`):** `rustls` `=0.23.46`, `rustls-pki-types` `=1.16.0`, `aes-gcm`
  `=0.10.3`, `chacha20poly1305` `=0.10.1`, `hmac` `=0.12.1`, `sha2` `=0.10.9`, `x25519-dalek` `=2.0.1` (`zeroize`),
  `ed25519-dalek` `=2.1.1`, `p256` `=0.13.2` (`ecdsa`, `sha256`), `aead` `=0.5.2`, `rand_core` `=0.6.4`, and
  `zeroize` `=1.9.1`.
- **Zero `rsa` crate:** `userland/afri-mail` omits `rsa` completely so `RUSTSEC-2023-0071` remains unreachable. TLS 1.3
  leaf signing uses `Ed25519` or `ECDSA P-256` only, and DKIM exclusively supports RFC 8463 `ed25519-sha256` with
  `VerifyingKey::verify_strict`.
- **Confinement, entropy, & audit:** `scripts/mesh-crypto-test.sh` and `scripts/wifi-crypto-test.sh` confine raw crypto
  crate imports in `userland/afri-mail` strictly to `userland/afri-mail/src/tls_srv.rs`, `userland/afri-mail/src/dkim.rs`,
  and `userland/afri-mail/src/auth.rs`, keeping `userland/afri-mail-proto` 100% external-crate-free. Randomness comes
  exclusively from `SYS_RANDOM_FILL` (`77`, fail-closed) and UTC time from `SYS_TIME_NOW` (`78`, fail-closed when unset).
  `scripts/build-afrihost.sh` builds `afri-mail` inside `/tmp/afrihost-canon` with all five soft-crypto cfgs, and
  `.github/workflows/audit.yml` runs `cargo audit` and `cargo vendor --locked` over `userland/afri-mail/Cargo.lock`.
  Local path-only `afri-mail-proto` `0.0.1` entries in the host fuzz lockfiles add zero
  external crates (`0` crates.io sources).

## Amendment: Ring-3 AfriCloud Pairing Confinement (29 Nov 2026, Wave 15A W15-1 AFR-0013)

Ring-3 `AFR-0013` one-step LAN node pairing and rotating UDP `:51821` discovery in `userland/afri-pair` (`SC-2`) extends
`mesh-noise` and `mesh-crypto` alongside `userland/afri-relay` (`0` new `vendor/` crates):
- **Reuses existing path crates only (`0` new `vendor/` crates):** `userland/afri-pair` depends solely on `mesh-noise`,
  `mesh-crypto`, `zeroize = "=1.9.1"`, and crate-free `userland/afri-pair-proto` (`#![no_std]`, `#![forbid(unsafe_code)]`,
  `0` external crates), sharing the exact `=2.0.1` / `=0.10.1` / `=1.9.1` pins already in `Cargo.lock`.
- **Kernel DRBG only & key immutability:** `userland/afri-pair` seeds pairing codes, nonces, and X25519 keys solely from
  `SYS_RANDOM_FILL` (`77`, fail-closed `E_NOSOURCE`) and monotonic timers from `SYS_CLOCK_MONOTONIC` (`79`). Static
  `node.sk` is seal-once immutable (`E_ROFS` on overwrite, delete, or rename once present), and freed heap blocks/VMOs
  are zeroized immediately.
- **Confinement, reproducible build, & audit:** `scripts/mesh-crypto-test.sh` confines `mesh-noise` / `mesh-crypto`
  imports strictly to `kernel/src/mesh/`, `userland/afri-relay/src/`, `userland/afri-sync/src/`, and `userland/afri-pair/src/` (keeping
  `userland/afri-pair-proto` crate-free), and `scripts/wifi-crypto-test.sh` verifies zero raw Wi-Fi crate hits.
  `scripts/build-afrihost.sh` and `scripts/repro-userland-check.sh` build `afri-pair-x86_64.bin` (`<= 256 KiB`) cleanly
  inside `/tmp/afrihost-canon`, and `.github/workflows/audit.yml` audits `userland/afri-pair/Cargo.lock`. Local path-only
  `afri-pair-proto` `0.0.1` entries in `fuzz-host` lockfiles add zero crates.io sources.

## Amendment: Ring-3 AfriSync SC-3 Replication & At-Rest Chunk Sealing (29 Nov 2026, Wave 15B W15-2 AFR-0014)

Ring-3 `AFR-0014` `Noise KK` replication and `AFRI_SYNC_CHUNK_V1` (`ChaCha20-Poly1305` + SHA-256) at-rest chunk sealing
in `userland/afri-sync` reuse ONLY crates already vendored in `vendor/` (`0` new `vendor/` crates):
- **Crates (exact pins, `default-features = false`):** path crates `afri-sync-proto` (`#![forbid(unsafe_code)]`, `0`
  external crates), `mesh-crypto`, and `mesh-noise`, plus `chacha20poly1305` `=0.10.1` (`alloc`), `sha2` `=0.10.9`,
  and `zeroize` `=1.9.1`.
- **Kernel DRBG only & zero `.data`/`.bss`:** `userland/afri-sync` sources static, ephemeral, and 12-byte `AFSC` AEAD
  nonces exclusively from `SYS_RANDOM_FILL` (`77`, fail-closed on `E_NOSOURCE`), wipes scratch and key buffers via
  `zeroize`, and zeroes freed heap blocks on `free()`.
- **Confinement & audit:** `scripts/mesh-crypto-test.sh` confines `mesh_crypto`/`mesh_noise` and `chacha20poly1305`/`sha2`
  in `afri-sync` strictly to `userland/afri-sync/src/`, keeping `userland/afri-sync-proto` 100% external-crate-free.
  `scripts/build-afrihost.sh` builds `afri-sync` inside `/tmp/afrihost-canon` with all five soft-crypto cfgs, and
  `.github/workflows/audit.yml` runs `cargo audit` and `cargo vendor --locked` over `userland/afri-sync/Cargo.lock`.
  Local path-only `afri-sync-proto` `0.0.1` entries in the host fuzz lockfiles add zero external crates (`0` crates.io
  sources).

## Amendment: Ring-3 AfriCloud AI Cluster Job Router & Webmail Loopback TLS Client (29 Nov 2026, Wave 15C W15-3 SC-5 & SC-8c)

Ring-3 `Noise KK` cluster AI job routing in `userland/afri-ai-cluster` and loopback `IMAPS`/`SMTPS` TLS 1.3 leaf-pinned
client + AEAD-sealed webmail session helpers in `userland/afri-httpd/src/tls_srv.rs` reuse ONLY crates already vendored
in `vendor/` (`0` new `vendor/` crates):
- **Crates (`userland/afri-ai-cluster`, exact pins, `default-features = false`):** path crates `afri-ai-cluster-proto`
  (`#![forbid(unsafe_code)]`, `0` external crates), `mesh-crypto`, and `mesh-noise`, plus `sha2` `=0.10.9` and `zeroize`
  `=1.9.1`. Zero `rsa`, zero `hmac`, zero crate RNG.
- **Crates (`userland/afri-httpd` webmail):** reuses existing `rustls` `=0.23.46`, `chacha20poly1305` `=0.10.1`, `hmac`
  `=0.12.1`, `sha2` `=0.10.9`, and `zeroize` `=1.9.1` already in `userland/afri-httpd/Cargo.lock`, confined strictly to
  `userland/afri-httpd/src/tls_srv.rs` (`afri-httpd-proto` remains 100% external-crate-free).
- **Kernel DRBG, clock, and zeroing:** `afri-ai-cluster` and `afri-httpd` webmail draw keys, session IDs, and AEAD nonces
  exclusively from `SYS_RANDOM_FILL` (`77`, fail-closed on `E_NOSOURCE`), enforce timeouts and session TTLs via
  `SYS_TIME_NOW` (`78`) / `SYS_CLOCK_MONOTONIC` (`79`), wipe secrets via `zeroize`, and zero freed heap blocks on `free()`.
- **Confinement & audit:** `scripts/mesh-crypto-test.sh` and `scripts/wifi-crypto-test.sh` confine `mesh_crypto`/`mesh_noise`
  and `sha2` in `afri-ai-cluster` strictly to `userland/afri-ai-cluster/src/`, keeping `userland/afri-ai-cluster-proto`
  and `userland/afri-httpd-proto` 100% external-crate-free. `scripts/build-afrihost.sh` builds both binaries inside
  `/tmp/afrihost-canon` with all five soft-crypto cfgs, and `.github/workflows/audit.yml` runs `cargo audit` and
  `cargo vendor --locked` over `userland/afri-ai-cluster/Cargo.lock`. Local path-only `afri-ai-cluster-proto` `0.0.1`
  entries in the host fuzz lockfiles add zero external crates (`0` crates.io sources).

## Audit Dispositions

`.cargo/audit.toml` records the technical dispositions for vendored lockfile advisories that do not apply to
AfriSovera OS builds, and the public-tree export retains `.cargo/audit.toml` alongside `.cargo/config.toml` so
both private and public `audit.yml` runs enforce the same vetted rules:

- **`RUSTSEC-2023-0071` (`rsa` `0.9.10`) and `RUSTSEC-2026-0387` (`crypto-bigint` `0.5.5`):** `userland/dira` holds no
  private keys (`NoKeys`) and uses RSA/ECDSA strictly for public-key certificate and handshake signature verification;
  no private-key decryption or signing path is linked.
- **`RUSTSEC-2026-0620` (`curve25519-dalek` `4.1.3` AVX-512 IFMA borrow propagation):** Unreachable across every target
  in AfriSovera OS. In `vendor/curve25519-dalek/src/backend/mod.rs` and `vendor/curve25519-dalek/src/backend/vector/mod.rs`,
  `BackendKind::Avx512` and `mod ifma` are compiled solely under `#[cfg(all(curve25519_dalek_backend = "simd", nightly))]`.
  `rust-toolchain.toml` pins stable Rust `1.97.1` (where `vendor/curve25519-dalek/build.rs` never emits `nightly`),
  `.cargo/config.toml` (`x86_64-unknown-uefi`) and `scripts/build-afrihost.sh` (`x86_64-unknown-none`) enforce
  `--cfg curve25519_dalek_backend="serial"`, ARM builds target `aarch64-unknown-none`, and `scripts/pc-nosimd-check.sh`
  verifies zero SIMD or IFMA instructions in the built binaries.
- **`RUSTSEC-2026-0626` (`snow` `0.9.6` `HandshakeState` error rollback):** Unreachable in any shipped ARM kernel, PC
  kernel, or ring-3 userland binary. `snow = "=0.9.6"` appears only in `mesh-noise/Cargo.toml` `[dev-dependencies]`
  (host-only reference interop tests) and detached host crate `mesh-link/Cargo.toml`. All shipped `Noise_XX` and
  `Noise_KK` handshakes execute on `mesh-noise::Handshake`, which sets `self.failed = true` on any write or read error
  and rejects all subsequent calls.

## Consequences

- The kernel's crypto rests on reviewed code, and the parts that are ours stay small enough to read.
- The repo grows by about 31 MB (61 crates, with fuzz-host's). The ARM image's panic strings change their path once, when `vendor/`
  arrives. Remapping the path is measured but not done (F2 design).
- Updating a crate is a deliberate act: a new pin, a fresh vendor, an audit run and an architect's verdict.
- Not chosen: writing the primitives ourselves (risk), or a cloud cache of crates instead of `vendor/` (builds
  would still depend on a network service, and the public source would not carry the licences).
