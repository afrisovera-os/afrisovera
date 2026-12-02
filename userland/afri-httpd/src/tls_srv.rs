//! Ring-3 TLS 1.3 server CryptoProvider + SigningKey isolation (`userland/afri-httpd`, ADR 0007 / Condition 3.2).
//! Strict TLS 1.3 only (`TLS13_AES_128_GCM_SHA256`, `TLS13_CHACHA20_POLY1305_SHA256`, `X25519`),
//! Ed25519 & ECDSA P-256 server signing only (zero `rsa`), `SYS_RANDOM_FILL` (77) entropy, and
//! `SYS_TIME_NOW` (78) clock failing closed when unset.

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::cipher::{
    make_tls13_aad, AeadKey, InboundOpaqueMessage, InboundPlainMessage, Iv, MessageDecrypter,
    MessageEncrypter, Nonce, OutboundOpaqueMessage, OutboundPlainMessage, PrefixedPayload,
    Tls13AeadAlgorithm, UnsupportedOperationError,
};
use rustls::crypto::{
    hash, hmac, tls13::HkdfUsingHmac, verify_tls13_signature, ActiveKeyExchange, CryptoProvider,
    GetRandomFailed, KeyProvider, SecureRandom, SharedSecret, SupportedKxGroup,
    WebPkiSupportedAlgorithms,
};
use rustls::pki_types::{
    alg_id, AlgorithmIdentifier, CertificateDer, InvalidSignature, PrivateKeyDer, ServerName,
    SubjectPublicKeyInfoDer, UnixTime,
};
use rustls::sign::{Signer, SigningKey};
use rustls::{
    CipherSuite, CipherSuiteCommon, ConnectionTrafficSecrets, ContentType, DigitallySignedStruct,
    NamedGroup, ProtocolVersion, SignatureAlgorithm, SignatureScheme, SupportedCipherSuite,
    Tls13CipherSuite,
};
use zeroize::{Zeroize, Zeroizing};

const SYS_RANDOM_FILL: u64 = 77;
const SYS_TIME_NOW: u64 = 78;
pub const H_RAND: u64 = 5;
pub const H_TIME: u64 = 6;

pub const IN_MAX: usize = 16384 + 256 + 5;
pub const OUT_MAX: usize = 16384 + 256 + 5;
pub const FRAGMENT: usize = 4096;

/// Fill `buf` via `SYS_RANDOM_FILL` (77); fails closed and wipes on failure.
pub fn random(buf: &mut [u8]) -> Result<(), ()> {
    for chunk in buf.chunks_mut(256) {
        let r = crate::sys5(
            SYS_RANDOM_FILL,
            H_RAND,
            chunk.as_mut_ptr() as u64,
            chunk.len() as u64,
            0,
            0,
        );
        if r != 0 {
            chunk.zeroize();
            return Err(());
        }
    }
    Ok(())
}

/// UTC Unix seconds from `SYS_TIME_NOW` (78), or `None` when clock is flagged unset (`flags & 1 != 0`).
pub fn now() -> Option<u64> {
    let mut t = [0u8; 16];
    if crate::sys5(SYS_TIME_NOW, H_TIME, t.as_mut_ptr() as u64, 0, 0, 0) != 0 {
        return None;
    }
    let secs = u64::from_le_bytes([t[0], t[1], t[2], t[3], t[4], t[5], t[6], t[7]]);
    let flags = u32::from_le_bytes([t[12], t[13], t[14], t[15]]);
    if flags & 1 != 0 || secs == 0 {
        return None;
    }
    Some(secs)
}

#[derive(Debug)]
struct Call77;
impl SecureRandom for Call77 {
    fn fill(&self, buf: &mut [u8]) -> Result<(), GetRandomFailed> {
        random(buf).map_err(|_| GetRandomFailed)
    }
}

struct Rng77;
impl rand_core::RngCore for Rng77 {
    fn next_u32(&mut self) -> u32 {
        let mut b = [0u8; 4];
        self.fill_bytes(&mut b);
        u32::from_le_bytes(b)
    }
    fn next_u64(&mut self) -> u64 {
        let mut b = [0u8; 8];
        self.fill_bytes(&mut b);
        u64::from_le_bytes(b)
    }
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        if random(dest).is_err() {
            panic!("tls: SYS_RANDOM_FILL failed");
        }
    }
    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core::Error> {
        self.fill_bytes(dest);
        Ok(())
    }
}
impl rand_core::CryptoRng for Rng77 {}

#[derive(Debug)]
pub struct Clock78;
impl rustls::time_provider::TimeProvider for Clock78 {
    fn current_time(&self) -> Option<UnixTime> {
        now().map(|s| UnixTime::since_unix_epoch(core::time::Duration::from_secs(s)))
    }
}

// ---------------------------------------------------------------------------
// ASN.1 DER parsing for PKCS#8 Ed25519 / ECDSA P-256 (zero external crates)
// ---------------------------------------------------------------------------

fn der_tlv(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let &tag = input.first()?;
    let &len_b = input.get(1)?;
    let (hdr, len) = if len_b & 0x80 == 0 {
        (2usize, len_b as usize)
    } else {
        let n = (len_b & 0x7F) as usize;
        if n == 0 || n > 2 || input.len() < 2 + n {
            return None;
        }
        let mut val = 0usize;
        for &b in &input[2..2 + n] {
            val = (val << 8) | (b as usize);
        }
        (2 + n, val)
    };
    let end = hdr.checked_add(len)?;
    if end > input.len() {
        return None;
    }
    Some((tag, &input[hdr..end], &input[end..]))
}

#[derive(Clone)]
struct Ed25519ServerKey {
    seed: Zeroizing<[u8; 32]>,
    spki: Vec<u8>,
}

impl fmt::Debug for Ed25519ServerKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Ed25519ServerKey([REDACTED])")
    }
}

impl SigningKey for Ed25519ServerKey {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
        if offered.contains(&SignatureScheme::ED25519) {
            Some(Box::new(self.clone()))
        } else {
            None
        }
    }
    fn public_key(&self) -> Option<SubjectPublicKeyInfoDer<'_>> {
        Some(SubjectPublicKeyInfoDer::from(self.spki.as_slice()))
    }
    fn algorithm(&self) -> SignatureAlgorithm {
        SignatureAlgorithm::ED25519
    }
}

impl Signer for Ed25519ServerKey {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, rustls::Error> {
        use ed25519_dalek::Signer as _;
        let sk = ed25519_dalek::SigningKey::from_bytes(&self.seed);
        let sig = sk.sign(message);
        Ok(sig.to_bytes().to_vec())
    }
    fn scheme(&self) -> SignatureScheme {
        SignatureScheme::ED25519
    }
}

#[derive(Clone)]
struct P256ServerKey {
    scalar: Zeroizing<[u8; 32]>,
    spki: Vec<u8>,
}

impl fmt::Debug for P256ServerKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("P256ServerKey([REDACTED])")
    }
}

impl SigningKey for P256ServerKey {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
        if offered.contains(&SignatureScheme::ECDSA_NISTP256_SHA256) {
            Some(Box::new(self.clone()))
        } else {
            None
        }
    }
    fn public_key(&self) -> Option<SubjectPublicKeyInfoDer<'_>> {
        Some(SubjectPublicKeyInfoDer::from(self.spki.as_slice()))
    }
    fn algorithm(&self) -> SignatureAlgorithm {
        SignatureAlgorithm::ECDSA
    }
}

impl Signer for P256ServerKey {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, rustls::Error> {
        use p256::ecdsa::signature::Signer as _;
        let sk = p256::ecdsa::SigningKey::from_slice(&*self.scalar)
            .map_err(|_| rustls::Error::General("p256 key error".into()))?;
        let sig: p256::ecdsa::DerSignature = sk.sign(message);
        Ok(sig.as_bytes().to_vec())
    }
    fn scheme(&self) -> SignatureScheme {
        SignatureScheme::ECDSA_NISTP256_SHA256
    }
}

fn parse_p256_sec1(der: &[u8]) -> Result<Arc<dyn SigningKey>, rustls::Error> {
    let (t0, seq, rest) = der_tlv(der).ok_or_else(|| rustls::Error::General("bad SEC1".into()))?;
    if t0 != 0x30 || !rest.is_empty() {
        return Err(rustls::Error::General("bad SEC1 outer".into()));
    }
    let (tv, _ver, r1) = der_tlv(seq).ok_or_else(|| rustls::Error::General("bad SEC1 ver".into()))?;
    let (tk, priv_bytes, _) = der_tlv(r1).ok_or_else(|| rustls::Error::General("bad SEC1 key".into()))?;
    if tv != 0x02 || tk != 0x04 || priv_bytes.len() > 32 || priv_bytes.is_empty() {
        return Err(rustls::Error::General("bad P256 scalar".into()));
    }
    let mut scalar = Zeroizing::new([0u8; 32]);
    let pad = 32 - priv_bytes.len();
    scalar[pad..].copy_from_slice(priv_bytes);
    let sk = p256::ecdsa::SigningKey::from_slice(&*scalar)
        .map_err(|_| rustls::Error::General("invalid P256 scalar".into()))?;
    let vk = p256::ecdsa::VerifyingKey::from(&sk);
    let ep = vk.to_encoded_point(false);
    let ep_bytes = ep.as_bytes();
    if ep_bytes.len() != 65 {
        return Err(rustls::Error::General("bad P256 point".into()));
    }
    let mut spki = Vec::with_capacity(91);
    spki.extend_from_slice(&[
        0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06,
        0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
    ]);
    spki.extend_from_slice(ep_bytes);
    Ok(Arc::new(P256ServerKey { scalar, spki }))
}

#[derive(Debug)]
struct ServerKeys;
impl KeyProvider for ServerKeys {
    fn load_private_key(
        &self,
        key: PrivateKeyDer<'static>,
    ) -> Result<Arc<dyn SigningKey>, rustls::Error> {
        match key {
            PrivateKeyDer::Pkcs8(der) => {
                let raw = der.secret_pkcs8_der();
                let (t0, seq, rest) =
                    der_tlv(raw).ok_or_else(|| rustls::Error::General("bad PKCS8".into()))?;
                if t0 != 0x30 || !rest.is_empty() {
                    return Err(rustls::Error::General("bad PKCS8 outer".into()));
                }
                let (tv, _ver, r1) =
                    der_tlv(seq).ok_or_else(|| rustls::Error::General("bad PKCS8 ver".into()))?;
                let (ta, alg, r2) =
                    der_tlv(r1).ok_or_else(|| rustls::Error::General("bad PKCS8 alg".into()))?;
                let (tk, pk_bytes, _) =
                    der_tlv(r2).ok_or_else(|| rustls::Error::General("bad PKCS8 key".into()))?;
                if tv != 0x02 || ta != 0x30 || tk != 0x04 {
                    return Err(rustls::Error::General("bad PKCS8 fields".into()));
                }
                let (to, oid, alg_rest) =
                    der_tlv(alg).ok_or_else(|| rustls::Error::General("bad PKCS8 OID".into()))?;
                if to != 0x06 {
                    return Err(rustls::Error::General("missing PKCS8 OID".into()));
                }
                // Ed25519 OID 1.3.101.112
                if oid == [0x2b, 0x65, 0x70] {
                    let (ts, seed_slice, srest) = der_tlv(pk_bytes)
                        .ok_or_else(|| rustls::Error::General("bad Ed25519 seed TLV".into()))?;
                    if ts != 0x04 || seed_slice.len() != 32 || !srest.is_empty() {
                        return Err(rustls::Error::General("bad Ed25519 seed".into()));
                    }
                    let mut seed = Zeroizing::new([0u8; 32]);
                    seed.copy_from_slice(seed_slice);
                    let sk = ed25519_dalek::SigningKey::from_bytes(&seed);
                    let vk = sk.verifying_key().to_bytes();
                    let mut spki = Vec::with_capacity(44);
                    spki.extend_from_slice(&[
                        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
                    ]);
                    spki.extend_from_slice(&vk);
                    return Ok(Arc::new(Ed25519ServerKey { seed, spki }));
                }
                // EC publicKey OID 1.2.840.10045.2.1 + prime256v1 OID 1.2.840.10045.3.1.7
                if oid == [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01] {
                    let (tp, curve_oid, _) = der_tlv(alg_rest)
                        .ok_or_else(|| rustls::Error::General("missing EC curve".into()))?;
                    if tp != 0x06 || curve_oid != [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07] {
                        return Err(rustls::Error::General("unsupported EC curve".into()));
                    }
                    return parse_p256_sec1(pk_bytes);
                }
                Err(rustls::Error::General("unsupported private key OID".into()))
            }
            PrivateKeyDer::Sec1(der) => parse_p256_sec1(der.secret_sec1_der()),
            _ => Err(rustls::Error::General("unsupported private key format".into())),
        }
    }
}

// ---------------------------------------------------------------------------
// Hash, HMAC, X25519, AEAD (matching userland/dira/src/tls.rs)
// ---------------------------------------------------------------------------

struct Sha256;
impl hash::Hash for Sha256 {
    fn start(&self) -> Box<dyn hash::Context> {
        use sha2::Digest;
        Box::new(Sha256Ctx(sha2::Sha256::new()))
    }
    fn hash(&self, data: &[u8]) -> hash::Output {
        use sha2::Digest;
        hash::Output::new(&sha2::Sha256::digest(data)[..])
    }
    fn output_len(&self) -> usize {
        32
    }
    fn algorithm(&self) -> hash::HashAlgorithm {
        hash::HashAlgorithm::SHA256
    }
}

struct Sha256Ctx(sha2::Sha256);
impl hash::Context for Sha256Ctx {
    fn fork_finish(&self) -> hash::Output {
        use sha2::Digest;
        hash::Output::new(&self.0.clone().finalize()[..])
    }
    fn fork(&self) -> Box<dyn hash::Context> {
        Box::new(Sha256Ctx(self.0.clone()))
    }
    fn finish(self: Box<Self>) -> hash::Output {
        use sha2::Digest;
        hash::Output::new(&self.0.finalize()[..])
    }
    fn update(&mut self, data: &[u8]) {
        use sha2::Digest;
        self.0.update(data);
    }
}

struct HmacSha256;
impl hmac::Hmac for HmacSha256 {
    fn with_key(&self, key: &[u8]) -> Box<dyn hmac::Key> {
        use ::hmac::Mac;
        match <::hmac::Hmac<sha2::Sha256> as Mac>::new_from_slice(key) {
            Ok(m) => Box::new(HmacKey(m)),
            Err(_) => unreachable!(),
        }
    }
    fn hash_output_len(&self) -> usize {
        32
    }
}

struct HmacKey(::hmac::Hmac<sha2::Sha256>);
impl hmac::Key for HmacKey {
    fn sign_concat(&self, first: &[u8], middle: &[&[u8]], last: &[u8]) -> hmac::Tag {
        use ::hmac::Mac;
        let mut m = self.0.clone();
        m.update(first);
        for x in middle {
            m.update(x);
        }
        m.update(last);
        hmac::Tag::new(&m.finalize().into_bytes()[..])
    }
    fn tag_len(&self) -> usize {
        32
    }
}

static SHA256: Sha256 = Sha256;
static HMAC_SHA256: HmacSha256 = HmacSha256;
static HKDF_SHA256: HkdfUsingHmac<'static> = HkdfUsingHmac(&HMAC_SHA256);

#[derive(Debug)]
struct X25519;
impl SupportedKxGroup for X25519 {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, rustls::Error> {
        let mut probe = [0u8; 1];
        random(&mut probe).map_err(|_| rustls::Error::FailedToGetRandomBytes)?;
        let secret = x25519_dalek::EphemeralSecret::random_from_rng(Rng77);
        let public = x25519_dalek::PublicKey::from(&secret);
        Ok(Box::new(X25519Kx { secret, public }))
    }
    fn name(&self) -> NamedGroup {
        NamedGroup::X25519
    }
}

struct X25519Kx {
    secret: x25519_dalek::EphemeralSecret,
    public: x25519_dalek::PublicKey,
}
impl ActiveKeyExchange for X25519Kx {
    fn complete(self: Box<Self>, peer: &[u8]) -> Result<SharedSecret, rustls::Error> {
        let peer: [u8; 32] = peer
            .try_into()
            .map_err(|_| rustls::Error::from(rustls::PeerMisbehaved::InvalidKeyShare))?;
        let shared = self.secret.diffie_hellman(&x25519_dalek::PublicKey::from(peer));
        if !shared.was_contributory() {
            return Err(rustls::PeerMisbehaved::InvalidKeyShare.into());
        }
        Ok(SharedSecret::from(&shared.as_bytes()[..]))
    }
    fn pub_key(&self) -> &[u8] {
        self.public.as_bytes()
    }
    fn group(&self) -> NamedGroup {
        NamedGroup::X25519
    }
}

static KX_X25519: X25519 = X25519;

const TAG: usize = 16;

struct EncBuf<'a>(&'a mut PrefixedPayload);
impl AsRef<[u8]> for EncBuf<'_> {
    fn as_ref(&self) -> &[u8] {
        self.0.as_ref()
    }
}
impl AsMut<[u8]> for EncBuf<'_> {
    fn as_mut(&mut self) -> &mut [u8] {
        self.0.as_mut()
    }
}
impl aead::Buffer for EncBuf<'_> {
    fn extend_from_slice(&mut self, other: &[u8]) -> aead::Result<()> {
        self.0.extend_from_slice(other);
        Ok(())
    }
    fn truncate(&mut self, len: usize) {
        self.0.truncate(len)
    }
}

struct DecBuf<'a, 'p>(&'a mut rustls::crypto::cipher::BorrowedPayload<'p>);
impl AsRef<[u8]> for DecBuf<'_, '_> {
    fn as_ref(&self) -> &[u8] {
        self.0
    }
}
impl AsMut<[u8]> for DecBuf<'_, '_> {
    fn as_mut(&mut self) -> &mut [u8] {
        self.0
    }
}
impl aead::Buffer for DecBuf<'_, '_> {
    fn extend_from_slice(&mut self, _: &[u8]) -> aead::Result<()> {
        unreachable!()
    }
    fn truncate(&mut self, len: usize) {
        self.0.truncate(len)
    }
}

struct Seal<A>(A, Iv);
impl<A: aead::AeadInPlace + Send + Sync> MessageEncrypter for Seal<A> {
    fn encrypt(&mut self, m: OutboundPlainMessage<'_>, seq: u64) -> Result<OutboundOpaqueMessage, rustls::Error> {
        let total = self.encrypted_payload_len(m.payload.len());
        let mut payload = PrefixedPayload::with_capacity(total);
        payload.extend_from_chunks(&m.payload);
        payload.extend_from_slice(&m.typ.to_array());
        let nonce = aead::Nonce::<A>::clone_from_slice(&Nonce::new(&self.1, seq).0);
        let aad = make_tls13_aad(total);
        self.0
            .encrypt_in_place(&nonce, &aad, &mut EncBuf(&mut payload))
            .map_err(|_| rustls::Error::EncryptError)?;
        Ok(OutboundOpaqueMessage::new(ContentType::ApplicationData, ProtocolVersion::TLSv1_2, payload))
    }
    fn encrypted_payload_len(&self, payload_len: usize) -> usize {
        payload_len + 1 + TAG
    }
}

struct Open<A>(A, Iv);
impl<A: aead::AeadInPlace + Send + Sync> MessageDecrypter for Open<A> {
    fn decrypt<'a>(&mut self, mut m: InboundOpaqueMessage<'a>, seq: u64) -> Result<InboundPlainMessage<'a>, rustls::Error> {
        let payload = &mut m.payload;
        let nonce = aead::Nonce::<A>::clone_from_slice(&Nonce::new(&self.1, seq).0);
        let aad = make_tls13_aad(payload.len());
        self.0
            .decrypt_in_place(&nonce, &aad, &mut DecBuf(payload))
            .map_err(|_| rustls::Error::DecryptError)?;
        m.into_tls13_unpadded_message()
    }
}

struct Aes128Gcm;
impl Tls13AeadAlgorithm for Aes128Gcm {
    fn encrypter(&self, key: AeadKey, iv: Iv) -> Box<dyn MessageEncrypter> {
        use aead::KeyInit;
        Box::new(Seal(aes_gcm::Aes128Gcm::new_from_slice(key.as_ref()).expect("16B"), iv))
    }
    fn decrypter(&self, key: AeadKey, iv: Iv) -> Box<dyn MessageDecrypter> {
        use aead::KeyInit;
        Box::new(Open(aes_gcm::Aes128Gcm::new_from_slice(key.as_ref()).expect("16B"), iv))
    }
    fn key_len(&self) -> usize {
        16
    }
    fn extract_keys(&self, key: AeadKey, iv: Iv) -> Result<ConnectionTrafficSecrets, UnsupportedOperationError> {
        Ok(ConnectionTrafficSecrets::Aes128Gcm { key, iv })
    }
}

struct ChaCha20Poly1305;
impl Tls13AeadAlgorithm for ChaCha20Poly1305 {
    fn encrypter(&self, key: AeadKey, iv: Iv) -> Box<dyn MessageEncrypter> {
        use aead::KeyInit;
        Box::new(Seal(chacha20poly1305::ChaCha20Poly1305::new_from_slice(key.as_ref()).expect("32B"), iv))
    }
    fn decrypter(&self, key: AeadKey, iv: Iv) -> Box<dyn MessageDecrypter> {
        use aead::KeyInit;
        Box::new(Open(chacha20poly1305::ChaCha20Poly1305::new_from_slice(key.as_ref()).expect("32B"), iv))
    }
    fn key_len(&self) -> usize {
        32
    }
    fn extract_keys(&self, key: AeadKey, iv: Iv) -> Result<ConnectionTrafficSecrets, UnsupportedOperationError> {
        Ok(ConnectionTrafficSecrets::Chacha20Poly1305 { key, iv })
    }
}

static AES128GCM: Aes128Gcm = Aes128Gcm;
static CHACHA: ChaCha20Poly1305 = ChaCha20Poly1305;

static TLS13_AES_128_GCM_SHA256: Tls13CipherSuite = Tls13CipherSuite {
    common: CipherSuiteCommon {
        suite: CipherSuite::TLS13_AES_128_GCM_SHA256,
        hash_provider: &SHA256,
        confidentiality_limit: 1 << 24,
    },
    hkdf_provider: &HKDF_SHA256,
    aead_alg: &AES128GCM,
    quic: None,
};
static TLS13_CHACHA20_POLY1305_SHA256: Tls13CipherSuite = Tls13CipherSuite {
    common: CipherSuiteCommon {
        suite: CipherSuite::TLS13_CHACHA20_POLY1305_SHA256,
        hash_provider: &SHA256,
        confidentiality_limit: u64::MAX,
    },
    hkdf_provider: &HKDF_SHA256,
    aead_alg: &CHACHA,
    quic: None,
};

#[derive(Debug)]
struct EcdsaP256;
impl rustls::pki_types::SignatureVerificationAlgorithm for EcdsaP256 {
    fn verify_signature(&self, key: &[u8], msg: &[u8], sig: &[u8]) -> Result<(), InvalidSignature> {
        use p256::ecdsa::signature::Verifier;
        let k = p256::ecdsa::VerifyingKey::from_sec1_bytes(key).map_err(|_| InvalidSignature)?;
        let s = p256::ecdsa::DerSignature::try_from(sig).map_err(|_| InvalidSignature)?;
        k.verify(msg, &s).map_err(|_| InvalidSignature)
    }
    fn public_key_alg_id(&self) -> AlgorithmIdentifier {
        alg_id::ECDSA_P256
    }
    fn signature_alg_id(&self) -> AlgorithmIdentifier {
        alg_id::ECDSA_SHA256
    }
}

#[derive(Debug)]
struct Ed25519V;
impl rustls::pki_types::SignatureVerificationAlgorithm for Ed25519V {
    fn verify_signature(&self, key: &[u8], msg: &[u8], sig: &[u8]) -> Result<(), InvalidSignature> {
        let key: [u8; 32] = key.try_into().map_err(|_| InvalidSignature)?;
        let k = ed25519_dalek::VerifyingKey::from_bytes(&key).map_err(|_| InvalidSignature)?;
        let s = ed25519_dalek::Signature::from_slice(sig).map_err(|_| InvalidSignature)?;
        k.verify_strict(msg, &s).map_err(|_| InvalidSignature)
    }
    fn public_key_alg_id(&self) -> AlgorithmIdentifier {
        alg_id::ED25519
    }
    fn signature_alg_id(&self) -> AlgorithmIdentifier {
        alg_id::ED25519
    }
}

static P256: EcdsaP256 = EcdsaP256;
static ED25519: Ed25519V = Ed25519V;

static ALGS: WebPkiSupportedAlgorithms = WebPkiSupportedAlgorithms {
    all: &[&P256, &ED25519],
    mapping: &[
        (SignatureScheme::ECDSA_NISTP256_SHA256, &[&P256]),
        (SignatureScheme::ED25519, &[&ED25519]),
    ],
};

static RANDOM: Call77 = Call77;
static KEYS: ServerKeys = ServerKeys;

pub fn provider() -> CryptoProvider {
    CryptoProvider {
        cipher_suites: alloc::vec![
            SupportedCipherSuite::Tls13(&TLS13_AES_128_GCM_SHA256),
            SupportedCipherSuite::Tls13(&TLS13_CHACHA20_POLY1305_SHA256),
        ],
        kx_groups: alloc::vec![&KX_X25519 as &'static dyn SupportedKxGroup],
        signature_verification_algorithms: ALGS,
        secure_random: &RANDOM,
        key_provider: &KEYS,
    }
}

pub fn build_server_config(cert_der: &[u8], key_der: &[u8]) -> Result<Arc<rustls::ServerConfig>, ()> {
    if cert_der.is_empty() {
        return Err(());
    }
    let mut certs = Vec::new();
    let mut cur = cert_der;
    while !cur.is_empty() {
        let (tag, _body, rest) = der_tlv(cur).ok_or(())?;
        if tag != 0x30 {
            return Err(());
        }
        let cert_len = cur.len() - rest.len();
        certs.push(CertificateDer::from(cur[..cert_len].to_vec()));
        cur = rest;
    }
    let key = PrivateKeyDer::Pkcs8(key_der.to_vec().into());
    let mut cfg = rustls::ServerConfig::builder_with_details(Arc::new(provider()), Arc::new(Clock78))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|_| ())?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|_| ())?;
    cfg.max_fragment_size = Some(FRAGMENT + 5);
    Ok(Arc::new(cfg))
}

/// Constant-time byte slice equality.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    core::hint::black_box(diff) == 0
}

#[derive(Debug)]
struct PinnedMailVerifier {
    pinned_sha256: [u8; 32],
}

impl ServerCertVerifier for PinnedMailVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        use sha2::Digest;
        if end_entity.is_empty() {
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::BadEncoding,
            ));
        }
        let digest: [u8; 32] = sha2::Sha256::digest(end_entity.as_ref()).into();
        if !ct_eq(&digest, &self.pinned_sha256) {
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::PeerIncompatible(
            rustls::PeerIncompatible::Tls12NotOffered,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &ALGS)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        ALGS.supported_schemes()
    }
}

/// Build strict TLS 1.3 loopback client config pinning exact leaf SHA-256 of `/etc/afrihost/mail/cert.der`.
pub fn build_mail_client_config(pinned_sha256: [u8; 32]) -> Result<Arc<rustls::ClientConfig>, ()> {
    if pinned_sha256 == [0u8; 32] {
        return Err(());
    }
    let mut cfg = rustls::ClientConfig::builder_with_details(Arc::new(provider()), Arc::new(Clock78))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|_| ())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedMailVerifier { pinned_sha256 }))
        .with_no_client_auth();
    cfg.max_fragment_size = Some(FRAGMENT + 5);
    Ok(Arc::new(cfg))
}

/// Domain-separated HMAC-SHA256 for Webmail session cookies and CSRF tokens.
pub fn webmail_hmac_sha256(key: &[u8; 32], parts: &[&[u8]]) -> [u8; 32] {
    use ::hmac::Mac;
    let mut mac = <::hmac::Hmac<sha2::Sha256> as Mac>::new_from_slice(key).expect("32B");
    for p in parts {
        mac.update(p);
    }
    mac.finalize().into_bytes().into()
}

/// Seal a 128-byte session credential block using `ChaCha20-Poly1305` (`128` B + `16` B tag).
pub fn webmail_aead_seal(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    pt: &[u8; 128],
    out: &mut [u8; 144],
) -> Result<(), ()> {
    use aead::{AeadInPlace, KeyInit};
    out[..128].copy_from_slice(pt);
    let cipher = chacha20poly1305::ChaCha20Poly1305::new_from_slice(key).map_err(|_| ())?;
    let tag = cipher
        .encrypt_in_place_detached(aead::Nonce::<chacha20poly1305::ChaCha20Poly1305>::from_slice(nonce), aad, &mut out[..128])
        .map_err(|_| ())?;
    out[128..144].copy_from_slice(tag.as_slice());
    Ok(())
}

/// Unseal a 128-byte session credential block using `ChaCha20-Poly1305`; wipes `pt_out` on error.
pub fn webmail_aead_open(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    ct_tag: &[u8; 144],
    pt_out: &mut [u8; 128],
) -> Result<(), ()> {
    use aead::{AeadInPlace, KeyInit};
    pt_out.copy_from_slice(&ct_tag[..128]);
    let cipher = chacha20poly1305::ChaCha20Poly1305::new_from_slice(key).map_err(|_| {
        pt_out.zeroize();
    })?;
    let tag = chacha20poly1305::Tag::from_slice(&ct_tag[128..144]);
    if cipher
        .decrypt_in_place_detached(
            aead::Nonce::<chacha20poly1305::ChaCha20Poly1305>::from_slice(nonce),
            aad,
            pt_out,
            tag,
        )
        .is_err()
    {
        pt_out.zeroize();
        return Err(());
    }
    Ok(())
}
