//! Dira's TLS 1.3 crypto provider for rustls (M2, DIRA_M2_BUILD_PLAN.md; the architect's verdict and five rules,
//! 22 Nov 2026). Our own glue on the RustCrypto 0.10 generation already vendored for the mesh, after rustls's own
//! provider example: TLS 1.3 only; suites TLS13_AES_128_GCM_SHA256 and TLS13_CHACHA20_POLY1305_SHA256; key exchange
//! X25519; HKDF through rustls's HkdfUsingHmac over HMAC-SHA256; certificate and handshake signatures ECDSA P-256 and
//! P-384, RSA PKCS#1 v1.5 and PSS (public keys only: no private-key RSA type is named anywhere here), Ed25519.
//! Rule 3: every random byte comes from call 77 (random_fill); nothing else makes randomness. Rule 1: time comes from
//! call 78 (time_now), and a clock flagged unset gives no time, so the date check refuses rather than being skipped.
//! A client holds no keys of its own: the key provider refuses every key.

use alloc::boxed::Box;
use alloc::sync::Arc;
use core::fmt;

use rustls::crypto::cipher::{
    make_tls13_aad, AeadKey, InboundOpaqueMessage, InboundPlainMessage, Iv, MessageDecrypter, MessageEncrypter,
    Nonce, OutboundOpaqueMessage, OutboundPlainMessage, PrefixedPayload, Tls13AeadAlgorithm, UnsupportedOperationError,
};
use rustls::crypto::{
    hash, hmac, tls13::HkdfUsingHmac, ActiveKeyExchange, CryptoProvider, GetRandomFailed, KeyProvider, SecureRandom,
    SharedSecret, SupportedKxGroup, WebPkiSupportedAlgorithms,
};
use rustls::pki_types::{alg_id, AlgorithmIdentifier, InvalidSignature, SignatureVerificationAlgorithm, UnixTime};
use rustls::{
    CipherSuite, CipherSuiteCommon, ConnectionTrafficSecrets, ContentType, NamedGroup, ProtocolVersion,
    SignatureScheme, SupportedCipherSuite, Tls13CipherSuite,
};

// ------------------------------------------------------------------------------------- randomness and time --

/// The calls the kernel grants Dira (pc/proc.rs; handle slots come from `Block`).
const SYS_RANDOM_FILL: u64 = 77;
const SYS_TIME_NOW: u64 = 78;

/// `buf` filled from call 77 (at most 256 bytes a call), or Err: no healthy strong source, the page refused.
pub fn random(buf: &mut [u8]) -> Result<(), ()> {
    let h = crate::block().rand_h;
    if h == 0xFF {
        buf.fill(0);
        return Err(());
    }
    for chunk in buf.chunks_mut(256) {
        let r = crate::sys(SYS_RANDOM_FILL, h as u64, chunk.as_mut_ptr() as u64, chunk.len() as u64, 0, 0);
        if r != 0 {
            chunk.fill(0);
            return Err(());
        }
    }
    Ok(())
}

/// UTC seconds from call 78, or None when the call fails or the clock is flagged unset (rule 1: never guessed).
pub fn now() -> Option<u64> {
    let h = crate::block().time_h;
    if h == 0xFF {
        return None;
    }
    let mut t = [0u8; 16];
    if crate::sys(SYS_TIME_NOW, h as u64, t.as_mut_ptr() as u64, 0, 0, 0) != 0 {
        return None;
    }
    let secs = u64::from_le_bytes(t[..8].try_into().ok()?);
    let flags = u32::from_le_bytes(t[12..16].try_into().ok()?);
    if flags & 1 != 0 {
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

/// rand_core over call 77, for x25519-dalek's ephemeral key (it panics on a failed fill, so the caller checks the
/// source first: `kx` asks for a byte before it makes the key).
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
            panic!("tls: the strong entropy source failed in the middle of a key");
        }
    }
    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core::Error> {
        self.fill_bytes(dest);
        Ok(())
    }
}
impl rand_core::CryptoRng for Rng77 {}

/// rustls's clock: call 78, None when the clock is unset (rustls then refuses the certificate, never skips the date).
#[derive(Debug)]
pub struct Clock78;
impl rustls::time_provider::TimeProvider for Clock78 {
    fn current_time(&self) -> Option<UnixTime> {
        now().map(|s| UnixTime::since_unix_epoch(core::time::Duration::from_secs(s)))
    }
}

#[derive(Debug)]
struct NoKeys;
impl KeyProvider for NoKeys {
    fn load_private_key(
        &self,
        _key: rustls::pki_types::PrivateKeyDer<'static>,
    ) -> Result<Arc<dyn rustls::sign::SigningKey>, rustls::Error> {
        Err(rustls::Error::General("Dira holds no private keys".into()))
    }
}

// --------------------------------------------------------------------------------------- hash and HMAC --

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
        // HMAC takes a key of any length, so this never fails
        match <::hmac::Hmac<sha2::Sha256> as Mac>::new_from_slice(key) {
            Ok(m) => Box::new(HmacKey(m)),
            Err(_) => unreachable!("HMAC accepts any key length"),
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

// ------------------------------------------------------------------------------------------ key exchange --

#[derive(Debug)]
struct X25519;
impl SupportedKxGroup for X25519 {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, rustls::Error> {
        // the source answers first, so the ephemeral key is never made from a failing one (Rng77 would panic)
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
        let peer: [u8; 32] = peer.try_into().map_err(|_| rustls::Error::from(rustls::PeerMisbehaved::InvalidKeyShare))?;
        let shared = self.secret.diffie_hellman(&x25519_dalek::PublicKey::from(peer));
        // a peer key of low order gives all zeros: refused (RFC 7748 section 6.1)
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

// --------------------------------------------------------------------------------- the record encryption --

/// The AEAD tag's length for both suites.
const TAG: usize = 16;

/// aead's in-place Buffer over rustls's payloads.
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
        unreachable!("decryption only shrinks the buffer")
    }
    fn truncate(&mut self, len: usize) {
        self.0.truncate(len)
    }
}

/// One AEAD, sealing TLS 1.3 records: the inner content type appended, the 5-byte header as additional data, the
/// per-record nonce from the static IV and the sequence number.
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
        Box::new(Seal(aes_gcm::Aes128Gcm::new_from_slice(key.as_ref()).expect("a 16-byte key"), iv))
    }
    fn decrypter(&self, key: AeadKey, iv: Iv) -> Box<dyn MessageDecrypter> {
        use aead::KeyInit;
        Box::new(Open(aes_gcm::Aes128Gcm::new_from_slice(key.as_ref()).expect("a 16-byte key"), iv))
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
        Box::new(Seal(chacha20poly1305::ChaCha20Poly1305::new_from_slice(key.as_ref()).expect("a 32-byte key"), iv))
    }
    fn decrypter(&self, key: AeadKey, iv: Iv) -> Box<dyn MessageDecrypter> {
        use aead::KeyInit;
        Box::new(Open(chacha20poly1305::ChaCha20Poly1305::new_from_slice(key.as_ref()).expect("a 32-byte key"), iv))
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

/// RFC 8446's limit for AES-GCM (2^24.5 records); ChaCha20-Poly1305 has none in practice.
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

// --------------------------------------------------------------------------------- signature verification --

#[derive(Debug)]
struct EcdsaP256;
impl SignatureVerificationAlgorithm for EcdsaP256 {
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
struct EcdsaP384;
impl SignatureVerificationAlgorithm for EcdsaP384 {
    fn verify_signature(&self, key: &[u8], msg: &[u8], sig: &[u8]) -> Result<(), InvalidSignature> {
        use p384::ecdsa::signature::Verifier;
        let k = p384::ecdsa::VerifyingKey::from_sec1_bytes(key).map_err(|_| InvalidSignature)?;
        let s = p384::ecdsa::DerSignature::try_from(sig).map_err(|_| InvalidSignature)?;
        k.verify(msg, &s).map_err(|_| InvalidSignature)
    }
    fn public_key_alg_id(&self) -> AlgorithmIdentifier {
        alg_id::ECDSA_P384
    }
    fn signature_alg_id(&self) -> AlgorithmIdentifier {
        alg_id::ECDSA_SHA384
    }
}

/// An RSA public key from the certificate (PKCS#1 RSAPublicKey DER), 2048 to 8192 bits: shorter is refused.
fn rsa_key(der: &[u8]) -> Result<rsa::RsaPublicKey, InvalidSignature> {
    use rsa::pkcs1::DecodeRsaPublicKey;
    use rsa::traits::PublicKeyParts;
    let k = rsa::RsaPublicKey::from_pkcs1_der(der).map_err(|_| InvalidSignature)?;
    let bits = k.n().bits();
    if !(2048..=8192).contains(&bits) {
        return Err(InvalidSignature);
    }
    Ok(k)
}

/// RSA verification only (rule 2: no private-key path; RUSTSEC-2023-0071 is about private-key operations).
#[derive(Debug)]
enum RsaV {
    Pkcs1Sha256,
    Pkcs1Sha384,
    Pkcs1Sha512,
    PssSha256,
    PssSha384,
    PssSha512,
}
impl SignatureVerificationAlgorithm for RsaV {
    fn verify_signature(&self, key: &[u8], msg: &[u8], sig: &[u8]) -> Result<(), InvalidSignature> {
        use rsa::signature::Verifier;
        let k = rsa_key(key)?;
        let r = match self {
            RsaV::Pkcs1Sha256 => rsa::pkcs1v15::VerifyingKey::<sha2::Sha256>::new(k)
                .verify(msg, &rsa::pkcs1v15::Signature::try_from(sig).map_err(|_| InvalidSignature)?),
            RsaV::Pkcs1Sha384 => rsa::pkcs1v15::VerifyingKey::<sha2::Sha384>::new(k)
                .verify(msg, &rsa::pkcs1v15::Signature::try_from(sig).map_err(|_| InvalidSignature)?),
            RsaV::Pkcs1Sha512 => rsa::pkcs1v15::VerifyingKey::<sha2::Sha512>::new(k)
                .verify(msg, &rsa::pkcs1v15::Signature::try_from(sig).map_err(|_| InvalidSignature)?),
            RsaV::PssSha256 => rsa::pss::VerifyingKey::<sha2::Sha256>::new(k)
                .verify(msg, &rsa::pss::Signature::try_from(sig).map_err(|_| InvalidSignature)?),
            RsaV::PssSha384 => rsa::pss::VerifyingKey::<sha2::Sha384>::new(k)
                .verify(msg, &rsa::pss::Signature::try_from(sig).map_err(|_| InvalidSignature)?),
            RsaV::PssSha512 => rsa::pss::VerifyingKey::<sha2::Sha512>::new(k)
                .verify(msg, &rsa::pss::Signature::try_from(sig).map_err(|_| InvalidSignature)?),
        };
        r.map_err(|_| InvalidSignature)
    }
    fn public_key_alg_id(&self) -> AlgorithmIdentifier {
        alg_id::RSA_ENCRYPTION
    }
    fn signature_alg_id(&self) -> AlgorithmIdentifier {
        match self {
            RsaV::Pkcs1Sha256 => alg_id::RSA_PKCS1_SHA256,
            RsaV::Pkcs1Sha384 => alg_id::RSA_PKCS1_SHA384,
            RsaV::Pkcs1Sha512 => alg_id::RSA_PKCS1_SHA512,
            RsaV::PssSha256 => alg_id::RSA_PSS_SHA256,
            RsaV::PssSha384 => alg_id::RSA_PSS_SHA384,
            RsaV::PssSha512 => alg_id::RSA_PSS_SHA512,
        }
    }
}

#[derive(Debug)]
struct Ed25519V;
impl SignatureVerificationAlgorithm for Ed25519V {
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
static P384: EcdsaP384 = EcdsaP384;
static RSA_PKCS1_256: RsaV = RsaV::Pkcs1Sha256;
static RSA_PKCS1_384: RsaV = RsaV::Pkcs1Sha384;
static RSA_PKCS1_512: RsaV = RsaV::Pkcs1Sha512;
static RSA_PSS_256: RsaV = RsaV::PssSha256;
static RSA_PSS_384: RsaV = RsaV::PssSha384;
static RSA_PSS_512: RsaV = RsaV::PssSha512;
static ED25519: Ed25519V = Ed25519V;

/// Every algorithm (certificate chains), and the TLS 1.3 handshake's schemes in order of preference. PKCS#1 v1.5 is
/// for certificates only: TLS 1.3 does not allow it in CertificateVerify, so it has no scheme here.
static ALGS: WebPkiSupportedAlgorithms = WebPkiSupportedAlgorithms {
    all: &[&P256, &P384, &RSA_PKCS1_256, &RSA_PKCS1_384, &RSA_PKCS1_512, &RSA_PSS_256, &RSA_PSS_384, &RSA_PSS_512, &ED25519],
    mapping: &[
        (SignatureScheme::ECDSA_NISTP256_SHA256, &[&P256]),
        (SignatureScheme::ECDSA_NISTP384_SHA384, &[&P384]),
        (SignatureScheme::ED25519, &[&ED25519]),
        (SignatureScheme::RSA_PSS_SHA256, &[&RSA_PSS_256]),
        (SignatureScheme::RSA_PSS_SHA384, &[&RSA_PSS_384]),
        (SignatureScheme::RSA_PSS_SHA512, &[&RSA_PSS_512]),
    ],
};

static RANDOM: Call77 = Call77;
static KEYS: NoKeys = NoKeys;

/// Dira's whole provider.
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

impl fmt::Debug for Sha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SHA-256")
    }
}

// ------------------------------------------------------------------------------------------- the connection --

/// Why a secure page was not loaded, in words a person can act on (each is a plain page; the architect's rules).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsFail {
    /// rule 1: this PC's clock is not set, so a certificate's dates cannot be checked; nothing is loaded
    ClockUnset,
    /// rule 3: no healthy strong entropy source, so no key can be made
    NoEntropy,
    /// the certificate does not check out (expired, another name, or no root Dira trusts)
    Certificate,
    /// the site speaks only TLS 1.2 or older; Dira speaks TLS 1.3 and never falls back
    OldTls,
    /// the address is not a name a certificate can carry
    BadName,
    /// the connection ended or broke before the page was whole
    Network,
    /// a buffer too small for what the site sent (never expected: the sizes are rustls's own limits)
    Buffer,
    /// anything else the handshake or a record refused
    Protocol,
}

impl TlsFail {
    pub fn text(self) -> &'static [u8] {
        match self {
            TlsFail::ClockUnset => b"This computer's clock is not set, so Dira cannot check the site's certificate dates; set the clock first.",
            TlsFail::NoEntropy => b"This computer has no strong source of random numbers, so Dira cannot make a secure connection.",
            TlsFail::Certificate => b"The site's certificate does not check out (expired, made for another name, or from an authority Dira does not trust).",
            TlsFail::OldTls => b"The site only speaks an older kind of secure connection (TLS 1.2 or older); Dira uses TLS 1.3 only.",
            TlsFail::BadName => b"This address cannot be checked against a certificate.",
            TlsFail::Network => b"The secure connection ended before the page was whole.",
            TlsFail::Buffer => b"The site sent a secure record larger than Dira allows.",
            TlsFail::Protocol => b"The secure connection failed.",
        }
    }
}

impl From<rustls::Error> for TlsFail {
    fn from(e: rustls::Error) -> Self {
        use rustls::{AlertDescription as A, Error as E};
        match e {
            E::InvalidCertificate(_) | E::InvalidCertRevocationList(_) => TlsFail::Certificate,
            E::AlertReceived(A::ProtocolVersion) | E::PeerIncompatible(_) => TlsFail::OldTls,
            E::FailedToGetCurrentTime => TlsFail::ClockUnset,
            E::FailedToGetRandomBytes => TlsFail::NoEntropy,
            _ => TlsFail::Protocol,
        }
    }
}

/// The incoming buffer: one whole TLS record at its largest (RFC 8446: 2^14 bytes of plaintext plus 256 of expansion,
/// and the 5-byte header). rustls joins handshake messages across records itself, up to its own fixed limit.
pub const IN_MAX: usize = 16384 + 256 + 5;
/// The outgoing buffer: the ClientHello, or one request record (max_fragment_size below caps a record's payload).
pub const OUT_MAX: usize = 4096 + 256 + 5;
/// Each record Dira writes carries at most this much (the request is one short GET).
pub const FRAGMENT: usize = 4096;

/// The client configuration: TLS 1.3 only, this provider, Mozilla's roots (webpki-roots), no client certificate, no
/// session resumption kept between pages (nothing is stored), and records written at most FRAGMENT bytes long.
fn config() -> Result<Arc<rustls::ClientConfig>, TlsFail> {
    let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let mut c = rustls::ClientConfig::builder_with_details(Arc::new(provider()), Arc::new(Clock78))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(TlsFail::from)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    c.max_fragment_size = Some(FRAGMENT + 5);
    c.resumption = rustls::client::Resumption::disabled();
    Ok(Arc::new(c))
}

/// One HTTPS request over an already dialled TCP connection: the TLS 1.3 handshake, `request` sent once, and every
/// byte of the answer handed to `sink` (which returns false to stop early). `send` writes all of its bytes or false;
/// `recv` reads at least one byte, or 0 at the peer's close, or None on an error. Rule 1 is checked before anything is
/// sent: an unset clock refuses at once. rustls's own state machine (no std: UnbufferedClientConnection).
pub fn https_get<S, R, K>(host: &str, request: &[u8], mut send: S, mut recv: R, mut sink: K) -> Result<(), TlsFail>
where
    S: FnMut(&[u8]) -> bool,
    R: FnMut(&mut [u8]) -> Option<usize>,
    K: FnMut(&[u8]) -> bool,
{
    use rustls::client::UnbufferedClientConnection;
    use rustls::unbuffered::{AppDataRecord, ConnectionState, UnbufferedStatus};
    if now().is_none() {
        return Err(TlsFail::ClockUnset);
    }
    let name = rustls::pki_types::ServerName::try_from(host).map_err(|_| TlsFail::BadName)?.to_owned();
    let mut conn = UnbufferedClientConnection::new(config()?, name).map_err(TlsFail::from)?;
    let mut inbuf = alloc::vec![0u8; IN_MAX];
    let mut in_len = 0usize;
    let mut outbuf = alloc::vec![0u8; OUT_MAX];
    let mut out_len = 0usize;
    let mut sent = false;
    loop {
        let UnbufferedStatus { mut discard, state } = conn.process_tls_records(&mut inbuf[..in_len]);
        let mut need_more = false;
        let mut finished = false;
        match state.map_err(TlsFail::from)? {
            ConnectionState::EncodeTlsData(mut st) => {
                out_len += st.encode(&mut outbuf[out_len..]).map_err(|_| TlsFail::Buffer)?;
            }
            ConnectionState::TransmitTlsData(st) => {
                if !send(&outbuf[..out_len]) {
                    return Err(TlsFail::Network);
                }
                out_len = 0;
                st.done();
            }
            ConnectionState::BlockedHandshake => need_more = true,
            ConnectionState::WriteTraffic(mut wt) => {
                if !sent {
                    out_len += wt.encrypt(request, &mut outbuf[out_len..]).map_err(|_| TlsFail::Buffer)?;
                    if !send(&outbuf[..out_len]) {
                        return Err(TlsFail::Network);
                    }
                    out_len = 0;
                    sent = true;
                } else {
                    need_more = true;
                }
            }
            ConnectionState::ReadTraffic(mut rt) => {
                while let Some(r) = rt.next_record() {
                    let AppDataRecord { discard: d, payload } = r.map_err(TlsFail::from)?;
                    discard += d;
                    if !sink(payload) {
                        finished = true;
                        break;
                    }
                }
            }
            ConnectionState::PeerClosed | ConnectionState::Closed => finished = true,
            _ => return Err(TlsFail::Protocol),
        }
        if discard != 0 {
            inbuf.copy_within(discard..in_len, 0);
            in_len -= discard;
        }
        if finished {
            return Ok(());
        }
        if need_more {
            if in_len == inbuf.len() {
                return Err(TlsFail::Buffer);
            }
            match recv(&mut inbuf[in_len..]) {
                Some(n) if n > 0 => in_len += n,
                _ => return Err(TlsFail::Network),
            }
        }
    }
}
