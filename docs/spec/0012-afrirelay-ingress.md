# AFR-0012: AfriRelay / AfriIngress CGNAT-Proof Domain Forwarding Protocol

| | |
|---|---|
| **Status** | **Designed** (Wave 13D Slice W13-4, SC-12a) |
| **Version** | 0.1 (2026-11-28) |
| **Editor** | Network engineer, with the chief architect |
| **Vectors** | `docs/spec/vectors/afr0012_vectors.py` (public RFC 7748 test keys only) |
| **Depends on** | AFR-0001 (§7.6, §7.9), AFR-0009 (Noise KK, ChaCha20-Poly1305, framing), ADR 0007 (ring-3 mesh confinement) |
| **Design** | Wave 13D Stage Plan (§4, SC-12a) |
| **Licence** | Apache-2.0 |

RFC 2119 key words apply. All wire integers are little-endian unless explicitly marked BE (such as TLS record lengths and TCP/IP port headers).

---

## 1. Motivation and Trust Model

Residential fiber routers, 4G/5G cellular modems, and Starlink dishes commonly place self-hosted AfriSovera OS servers behind Carrier-Grade NAT (`100.64.0.0/10`) with zero reachable inbound WAN ports. `AFR-0012` specifies a clean-room, zero-knowledge domain-to-private-cloud forwarding tunnel so a private server behind CGNAT dials outbound to a public Edge Relay (running `userland/afri-relay`), while TLS 1.3 leaf keys and HTTP plaintext remain strictly confined to the private server.

**Core Security Guarantees:**
1. **Zero TLS private keys and zero HTTP plaintext on the Edge Relay:** The Edge Relay terminates only the outer TCP `:443` / `:80` socket and inspects only the unencrypted TLS `ClientHello` `server_name` (`SNI`, `0x0000`) extension or port-`80` `/.well-known/acme-challenge/<token>` request line + `Host:` header. Raw TLS 1.3 handshake and application records pass untouched through `RELAY_DATA` (`0x12`) over the authenticated `Noise KK` tunnel directly to the private server's `afri-httpd` (`SC-8b`).
2. **Pre-Handshake `session_epoch` Anti-Replay:** A monotonic `session_epoch: u64` persisted on `afrifs` V3 is transmitted as an 8-byte cleartext link prefix before Noise message 1 and mixed into the `Noise KK` prologue. Both sides compute the exact same 29-byte prologue, so any wire tampering with those 8 bytes causes Noise message 1 AEAD authentication to fail immediately.
3. **Relay-Side Domain Authorization ACL (`(peer_static_x25519_pk -> allowed_domains)`):** The Edge Relay binds each authenticated peer's 32-byte static X25519 public key to an explicit allowlist of exact hostnames or `*.domain` wildcards. Unlisted or cross-tenant domain claims in `RELAY_REGISTER` are rejected with `CLOSE` (`0x06`) reason `0x07` (`UnauthorizedDomain`).
4. **Ring-3 Privilege Isolation:** `userland/afri-relay` executes in CPL 3 under `ADR 0007` using `mesh-noise` and `mesh-crypto`, seeding all keys and ephemerals exclusively from `SYS_RANDOM_FILL` (`77`, fail-closed), enforcing `#![forbid(unsafe_code)]` wire parsing via `userland/afri-sni-proto`, and clamping wire segments to `<= 1452` B when `afrilink_is_pppoe(out_if)` is active.

---

## 2. Context String, Pre-Handshake `session_epoch` Framing, & Noise KK Handshake

### 2.1 Context String & Prologue

Registered in `docs/spec/README.md`:
- `AFRISOVERA-RELAY-V1\0` (20 bytes ASCII including trailing NUL)

The `Noise_KK_25519_ChaChaPoly_SHA256` handshake prologue is exactly **29 bytes**:

```text
prologue = "AFRISOVERA-RELAY-V1\0" (20 B) || transport_byte (0x04, 1 B) || u64le(session_epoch) (8 B)
```

where `transport_byte = 0x04` matches `AFR-0009` §4.1 internet bridge binding (`TCP` port `4401`).

### 2.2 Mandatory Pre-Handshake `session_epoch` Link Prefix

Before sending Noise KK message 1, the initiator (Private Server connector) MUST send the **8-byte cleartext `u64le(session_epoch)` link prefix** on TCP `:4401` immediately ahead of the `u16le` length-prefixed Noise message 1:

```text
Initiator -> Responder:
  [0..8]   u64le(session_epoch)          (8 B cleartext prefix)
  [8..10]  u16le(m1_len)                 (0x0030 = 48 B for empty payload)
  [10..]   Noise KK msg 1                (e || es || ss || AEAD(h, 0, ""))

Responder -> Initiator:
  [0..2]   u16le(m2_len)                 (0x0030 = 48 B for empty payload)
  [2..]    Noise KK msg 2                (e || ee || se || AEAD(h, 1, ""))
```

**Responder Verification Rules (strict order):**
1. Read `session_epoch = u64le(prefix[0..8])`.
2. Check monotonic epoch against persisted `last_accepted_epoch[peer_pk]` (persisted on `afrifs` V3 before acknowledging `RELAY_REGISTER`). If `session_epoch == 0` or `session_epoch <= last_accepted_epoch[peer_pk]`, the responder MAY reject before or after reading Noise message 1; if Noise message 1 completes first, send `CLOSE` (`0x06`) with reason `0x08` (`StaleEpoch`) and close the socket.
3. Construct the 29-byte `prologue` using that exact `session_epoch` and run `Handshake::kk_responder(relay_sk, eph_sk, expected_peer_pk, &prologue)`.
4. Read Noise message 1 (`read_message`). Because `prologue` is mixed into the Noise handshake hash `h` before `es` and `ss`, any wire modification to the 8-byte `u64le(session_epoch)` prefix causes Noise message 1's 16-byte ChaCha20-Poly1305 tag check to fail immediately (`CLOSE 0x01` `NoiseFailure` / drop).
5. Write Noise message 2 (`write_message`) and split `(send_cipher, recv_cipher)` on both sides.

**Monotonic Persistence:** On the Private Server, `session_epoch` is incremented by `1` on every connector start/reconnect and synced to `afrifs` V3 (`fs.sync()`) before dialing `:4401`. On the Edge Relay, `last_accepted_epoch[peer_pk]` is updated to `session_epoch` and synced via `fs.sync()` inside `/etc/afrihost/relay/` before accepting `RELAY_OPEN`.

---

## 3. Multiplex Wire Format (`0x10..=0x16`)

After Noise KK completes, every transport record is carried inside an `AFR-0009` §4.2 `u16le(ct_len) || ChaCha20Poly1305(pt)` frame with plaintext payload length `1..=16,384` bytes (`<= 16,384` B per frame; ciphertext length `<= 16,400` B).

Byte `0` of the decrypted plaintext is `type`:

| Type | Name | Direction | Body Layout |
|---|---|---|---|
| `0x06` | `CLOSE` | Either | `u8 reason` (reuses `AFR-0009` §9 `0x00..=0x06` plus `0x07` `UnauthorizedDomain`, `0x08` `StaleEpoch`) |
| `0x10` | `RELAY_REGISTER` | Server -> Relay | `u64le session_epoch`, `u16le caps_bitmap` (`BIT_HTTPS_443 = 1`, `BIT_ACME_80 = 2`), `u8 n_domains (1..=16)`, repeated `n_domains` x `(u8 len, ascii_domain_bytes)` |
| `0x11` | `RELAY_OPEN` | Relay -> Server | `u32le stream_id`, `u8 proto` (`0x01` TLS-443, `0x02` HTTP-80-ACME), `u16le dst_port`, `u32le init_window` (default `65,536` B), `u16le sni_len`, `sni_bytes` |
| `0x12` | `RELAY_DATA` | Either | `u32le stream_id`, `raw_bytes` (`1..=16,379` B; untouched TLS `ClientHello` + TLS 1.3 records, or port-80 ACME bytes) |
| `0x13` | `RELAY_WINDOW` | Either | `u32le stream_id`, `u32le credit_bytes` (`1..=262,144` B; grants additional send window on `stream_id`) |
| `0x14` | `RELAY_CLOSE` | Either | `u32le stream_id`, `u8 reason` (`0x00` normal EOF, `0x01` upstream reset, `0x02` idle/deadline, `0x03` flow/protocol error) |
| `0x15` | `RELAY_PING` | Either | `u64le seq`, `u64le uptime_ms` (`3 s` keepalive interval) |
| `0x16` | `RELAY_PONG` | Either | `u64le seq`, `u64le uptime_ms` (echoes `RELAY_PING.seq` with responder `uptime_ms`) |

### 3.1 `CLOSE` (`0x06`) Reason Codes

| Code | Name | Condition |
|---|---|---|
| `0x00` | `NormalClose` | Clean tunnel shutdown |
| `0x01` | `NoiseFailure` | Handshake or AEAD decrypt failure |
| `0x02` | `MalformedRecord` | Invalid frame length, unknown required state, or malformed TLV |
| `0x05` | `BudgetExceeded` | Stream table or per-tenant byte cap exceeded |
| `0x07` | `UnauthorizedDomain` | `RELAY_REGISTER` claims a domain not permitted by `acl[peer_pk]` |
| `0x08` | `StaleEpoch` | `session_epoch <= last_accepted_epoch[peer_pk]` in handshake or `RELAY_REGISTER` |

---

## 4. Relay-Side ACL, SNI Routing, Backpressure, & Handover Grace

1. **Relay-Side Domain Authorization ACL:**
   - The Edge Relay maintains a pinned table `(peer_static_x25519_pk: [u8; 32], allowed_domains: [&str; 16])`.
   - Each entry in `allowed_domains` is normalized lowercase ASCII (`<= 253` B) and is either an exact hostname (`app.afrisovera.test`) or a single leading wildcard (`*.afrisovera.test`, matching one or more non-empty labels before `.afrisovera.test`, never matching bare `afrisovera.test` unless explicitly listed).
   - Wildcard `*` alone MUST NEVER be accepted in any ACL or manifest.
   - Upon receiving `0x10` `RELAY_REGISTER`:
     - Verify `body.session_epoch == handshake_session_epoch` and `body.session_epoch > last_accepted_epoch[peer_pk]` (else send `CLOSE 0x08` `StaleEpoch` and tear down).
     - Verify `1 <= n_domains <= 16`. Normalize each claimed domain and check `acl.permits(authenticated_peer_pk, domain)`. If ANY domain fails, send `CLOSE 0x07` `UnauthorizedDomain` and close the tunnel immediately.
2. **External `:443` SNI & `:80` ACME Ingress (`userland/afri-sni-proto`):**
   - Apply a strict **`<= 5 s` initial header/ClientHello deadline** (Slowloris defense) on newly accepted `:443` and `:80` sockets. Drop uncompleted connections cleanly.
   - On `:443`: parse TLS Record `0x16` (`0x0301..=0x0304`, `<= 4,096` B) -> Handshake `ClientHello` (`0x01`) -> `server_name` (`0x0000`, type `0x00`). Normalize hostname; look up an active registered tunnel owning that domain. If none matches, drop the client connection with zero `RELAY_OPEN` sent. Otherwise allocate `stream_id`, send `RELAY_OPEN(stream_id, 0x01, 443, 65536, host)` followed by `RELAY_DATA(stream_id, buffered_raw_client_bytes)`, and splice encrypted bytes both ways untouched.
   - On `:80`: inspect only the first HTTP request line and `Host:` header. If the request path is `/.well-known/acme-challenge/<token>` with `[A-Za-z0-9_-]{16,128}` and `Host:` matches a registered tunnel with `BIT_ACME_80`, open `RELAY_OPEN(stream_id, 0x02, 80, 65536, host)` and splice raw HTTP bytes; otherwise emit a direct `301 Moved Permanently` redirect to `https://<host><path>` without forwarding through the tunnel.
3. **Per-Stream Credit Backpressure:**
   - Default `init_window = 65,536` bytes per `stream_id`. Each sender tracks `tx_credit[stream_id]`, deducting `raw_bytes.len()` on each `RELAY_DATA` and pausing reads on the paired local socket when `tx_credit == 0` until `RELAY_WINDOW(stream_id, credit_bytes)` arrives.
   - Maximum concurrent streams per tunnel is bounded (`MAX_TUNNEL_STREAMS = 16`) to prevent memory exhaustion on low-RAM edge relays.
4. **Starlink / Multi-WAN Handover Grace (`25 s`):**
   - `RELAY_PING` (`0x15`) / `RELAY_PONG` (`0x16`) run every `3 s`.
   - If the TCP `:4401` carrier drops during an `AfriLink` WAN handover (`< 2 s` failover or Starlink `18 s` handoff), the Edge Relay holds the peer's domain registration slot reserved for `25 s` (`HANDOVER_GRACE_MS = 25_000`). A fresh `Noise KK` connection from the same `peer_pk` with a strictly greater `session_epoch` supersedes the stale socket atomically.

---

## 5. Test Vectors

Self-checking Python vectors live in `docs/spec/vectors/afr0012_vectors.py`, using RFC 7748 §6.1 test keys (`Alice` = Private Server connector, `Bob` = Edge Relay) with public ephemeral test scalars:
1. Valid `Noise_KK_25519_ChaChaPoly_SHA256` handshake with 8-byte cleartext `session_epoch = 1` prefix + 29-byte prologue `AFRISOVERA-RELAY-V1\0 || 0x04 || u64le(1)`, matching `h` and transport round-trip.
2. Negative vector: flipping 1 bit in the 8-byte cleartext `u64le(session_epoch)` prefix causes responder Noise message 1 AEAD verification to fail (`InvalidTag`).
3. Canonical `RELAY_REGISTER`, `RELAY_OPEN`, `RELAY_DATA`, `RELAY_WINDOW`, `RELAY_CLOSE`, `RELAY_PING`, `RELAY_PONG` frames.
4. Negative ACL vector: `RELAY_REGISTER` claiming `evil.test` when `acl[Alice]` allows only `app.afrisovera.test` produces `CLOSE 0x07` (`UnauthorizedDomain`).
5. Negative epoch vector: replayed `session_epoch <= last_accepted_epoch` produces `CLOSE 0x08` (`StaleEpoch`).
