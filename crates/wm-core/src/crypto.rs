//! Small, audited building blocks: Argon2id for passwords, XChaCha20-Poly1305 for data,
//! X25519 + HKDF-SHA256 to seal to a public key, and Ed25519 signatures.

use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use curve25519_dalek::montgomery::MontgomeryPoint;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::error::{Error, Result};

pub const KEY_LEN: usize = 32;
pub const NONCE_LEN: usize = 24;
pub type Key = Zeroizing<[u8; KEY_LEN]>;

/// Argon2id bounds for parameters read from a file (a header, a backup). Anything outside
/// them is refused before Argon2 runs: a crafted file must not be able to ask for 4 GiB
/// of memory or hours of work.
const KDF_MIN_M: u32 = 8 * 1024;
const KDF_MAX_M: u32 = 1024 * 1024;
const KDF_MAX_T: u32 = 10;
const KDF_MAX_P: u32 = 16;
const SALT_MIN: usize = 8;
const SALT_MAX: usize = 64;

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("the OS random number generator failed");
    b
}

pub fn random_key() -> Key {
    Zeroizing::new(random_bytes::<KEY_LEN>())
}

pub fn b64(data: &[u8]) -> String {
    B64.encode(data)
}

pub fn unb64(s: &str) -> Result<Vec<u8>> {
    B64.decode(s.trim()).map_err(|_| Error::Crypto)
}

/// Decodes exactly 32 bytes of base64 (a public key or a key).
pub fn unb64_32(s: &str) -> Result<[u8; 32]> {
    let raw = Zeroizing::new(unb64(s)?);
    raw.as_slice().try_into().map_err(|_| Error::Crypto)
}

/// Argon2id parameters, stored next to whatever they protect.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct KdfParams {
    pub alg: String,
    /// Memory in KiB.
    pub m: u32,
    pub t: u32,
    pub p: u32,
    pub salt: String,
}

impl KdfParams {
    /// RFC 9106 second recommended option: t=3, p=4, m=64 MiB, 128-bit salt.
    pub fn recommended() -> Self {
        KdfParams { alg: "argon2id".into(), m: 64 * 1024, t: 3, p: 4, salt: b64(&random_bytes::<16>()) }
    }

    /// Cheap parameters for tests only.
    #[cfg(test)]
    pub fn fast() -> Self {
        KdfParams { alg: "argon2id".into(), m: 1024, t: 1, p: 1, salt: b64(&random_bytes::<16>()) }
    }

    /// The same cost with a fresh salt.
    pub fn resalted(&self) -> Self {
        KdfParams { salt: b64(&random_bytes::<16>()), ..self.clone() }
    }

    /// Refuses parameters that are too weak or would cost unbounded memory or time.
    pub fn check(&self) -> Result<Vec<u8>> {
        if self.alg != "argon2id" {
            return Err(Error::Invalid(format!("unsupported KDF {}", self.alg)));
        }
        // Unit tests use 1 MiB to stay fast; nothing else may go below 8 MiB.
        if self.m < KDF_MIN_M && !cfg!(test) {
            return Err(Error::Invalid("KDF parameters are too weak".into()));
        }
        if self.m > KDF_MAX_M || !(1..=KDF_MAX_T).contains(&self.t) || !(1..=KDF_MAX_P).contains(&self.p) {
            return Err(Error::Invalid("KDF parameters are out of range".into()));
        }
        let salt = unb64(&self.salt)?;
        if !(SALT_MIN..=SALT_MAX).contains(&salt.len()) {
            return Err(Error::Invalid("KDF salt has the wrong length".into()));
        }
        Ok(salt)
    }
}

pub fn derive_key(password: &str, params: &KdfParams) -> Result<Key> {
    let salt = params.check()?;
    let p = Params::new(params.m, params.t, params.p, Some(KEY_LEN)).map_err(|_| Error::Crypto)?;
    // Our own memory blocks, wiped afterwards: Argon2's working memory holds values derived
    // from the password.
    let mut blocks = Zeroizing::new(vec![argon2::Block::new(); p.block_count()]);
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, p);
    let mut out = Zeroizing::new([0u8; KEY_LEN]);
    argon.hash_password_into_with_memory(password.as_bytes(), &salt, out.as_mut(), &mut blocks[..]).map_err(|_| Error::Crypto)?;
    Ok(out)
}

/// Encrypts `plain` and returns `nonce || ciphertext`.
pub fn seal(key: &[u8; KEY_LEN], plain: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
    let cipher = XChaCha20Poly1305::new_from_slice(key).map_err(|_| Error::Crypto)?;
    let nonce_bytes = random_bytes::<NONCE_LEN>();
    let nonce = XNonce::try_from(&nonce_bytes[..]).map_err(|_| Error::Crypto)?;
    let ct = cipher.encrypt(&nonce, Payload { msg: plain, aad }).map_err(|_| Error::Crypto)?;
    let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Decrypts `nonce || ciphertext`. Any tampering fails authentication.
pub fn open(key: &[u8; KEY_LEN], sealed: &[u8], aad: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    if sealed.len() < NONCE_LEN + 16 {
        return Err(Error::Crypto);
    }
    let cipher = XChaCha20Poly1305::new_from_slice(key).map_err(|_| Error::Crypto)?;
    let nonce = XNonce::try_from(&sealed[..NONCE_LEN]).map_err(|_| Error::Crypto)?;
    let plain = cipher.decrypt(&nonce, Payload { msg: &sealed[NONCE_LEN..], aad }).map_err(|_| Error::Crypto)?;
    Ok(Zeroizing::new(plain))
}

/// `open` for a sealed 32-byte key.
pub fn open_key(key: &[u8; KEY_LEN], sealed: &[u8], aad: &[u8]) -> Result<Key> {
    key_from_slice(&open(key, sealed, aad)?)
}

/// Copies exactly 32 bytes into a key.
pub fn key_from_slice(bytes: &[u8]) -> Result<Key> {
    let mut k = Zeroizing::new([0u8; KEY_LEN]);
    if bytes.len() != KEY_LEN {
        return Err(Error::Crypto);
    }
    k.copy_from_slice(bytes);
    Ok(k)
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    use sha2::Digest;
    sha2::Sha256::digest(data).into()
}

/// SHA-256 over a domain and parts, each length-prefixed, fed straight to the hash: for
/// secret inputs, which then never sit in another buffer.
pub fn sha256_parts(domain: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    for p in std::iter::once(domain).chain(parts.iter().copied()) {
        h.update((p.len() as u64).to_be_bytes());
        h.update(p);
    }
    h.finalize().into()
}

pub fn sha256_hex(data: &[u8]) -> String {
    sha256(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// HKDF-SHA256 to one 32-byte key.
pub fn hkdf(ikm: &[u8], salt: &[u8], info: &[u8]) -> Key {
    let mut out = Zeroizing::new([0u8; KEY_LEN]);
    hkdf::Hkdf::<sha2::Sha256>::new(Some(salt), ikm).expand(info, out.as_mut()).expect("32 bytes is a valid HKDF-SHA256 length");
    out
}

/// Builds unambiguous bytes to authenticate (AEAD additional data, signed messages): a
/// domain, then fields that each carry their length, so no two field lists encode alike.
/// Wiped on drop; secret inputs go through `sha256_parts` instead.
pub struct Transcript(Vec<u8>);

impl Drop for Transcript {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

impl Transcript {
    pub fn new(domain: &[u8]) -> Self {
        let mut t = Transcript(Vec::with_capacity(128));
        t.bytes(domain);
        t
    }

    pub fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.0.extend_from_slice(&(b.len() as u64).to_be_bytes());
        self.0.extend_from_slice(b);
        self
    }

    pub fn str(&mut self, s: &str) -> &mut Self {
        self.bytes(s.as_bytes())
    }

    pub fn u64(&mut self, n: u64) -> &mut Self {
        self.0.extend_from_slice(&n.to_be_bytes());
        self
    }

    pub fn i64(&mut self, n: i64) -> &mut Self {
        self.0.extend_from_slice(&n.to_be_bytes());
        self
    }

    /// The bytes, taken out (no copy is left behind).
    pub fn finish(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.0)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

// ------------------------------------------------------------------ X25519

/// The X25519 public key of a 32-byte secret (clamped as RFC 7748 says).
pub fn x25519_public(secret: &[u8; KEY_LEN]) -> [u8; 32] {
    MontgomeryPoint::mul_base_clamped(*secret).to_bytes()
}

fn x25519(secret: &[u8; KEY_LEN], public: &[u8; 32]) -> Result<Key> {
    let shared = Zeroizing::new(MontgomeryPoint(*public).mul_clamped(*secret).to_bytes());
    // A low-order public key gives an all-zero secret that anyone can compute.
    if shared.iter().all(|&b| b == 0) {
        return Err(Error::Crypto);
    }
    key_from_slice(shared.as_ref())
}

/// Seals `plain` to an X25519 public key: an ephemeral key pair, HKDF-SHA256 over the
/// shared secret (salted with both public keys, `info` for domain separation), then
/// XChaCha20-Poly1305 with `aad`. Returns `ephemeral public || nonce || ciphertext`.
pub fn seal_to(public: &[u8; 32], plain: &[u8], info: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
    let eph = random_key();
    let eph_pub = x25519_public(&eph);
    let key = hkdf(x25519(&eph, public)?.as_ref(), &[eph_pub.as_slice(), public].concat(), info);
    let mut out = eph_pub.to_vec();
    out.extend_from_slice(&seal(&key, plain, aad)?);
    Ok(out)
}

/// Opens what `seal_to` sealed for the public key of `secret`.
pub fn open_from(secret: &[u8; KEY_LEN], sealed: &[u8], info: &[u8], aad: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    if sealed.len() < 32 {
        return Err(Error::Crypto);
    }
    let (eph_pub, rest) = sealed.split_at(32);
    let eph_pub: [u8; 32] = eph_pub.try_into().map_err(|_| Error::Crypto)?;
    let public = x25519_public(secret);
    let key = hkdf(x25519(secret, &eph_pub)?.as_ref(), &[eph_pub.as_slice(), &public].concat(), info);
    open(&key, rest, aad)
}

// ------------------------------------------------------------------ Ed25519

pub fn ed25519_public(seed: &[u8; KEY_LEN]) -> [u8; 32] {
    ed25519_dalek::SigningKey::from_bytes(seed).verifying_key().to_bytes()
}

pub fn ed25519_sign(seed: &[u8; KEY_LEN], msg: &[u8]) -> [u8; 64] {
    use ed25519_dalek::Signer;
    ed25519_dalek::SigningKey::from_bytes(seed).sign(msg).to_bytes()
}

/// Strict verification (no weak keys, no malleable signatures).
pub fn ed25519_verify(public: &[u8; 32], msg: &[u8], sig: &[u8]) -> Result<()> {
    let key = ed25519_dalek::VerifyingKey::from_bytes(public).map_err(|_| Error::Crypto)?;
    let sig: [u8; 64] = sig.try_into().map_err(|_| Error::Crypto)?;
    key.verify_strict(msg, &ed25519_dalek::Signature::from_bytes(&sig)).map_err(|_| Error::Crypto)
}

// ------------------------------------------------------------------ keys in memory

const PAGE: usize = 4096;

#[repr(C, align(4096))]
struct Page([u8; PAGE]);

/// A 32-byte key on a page of its own, kept out of swap (`mlock`, `VirtualLock` on
/// Windows) and out of core dumps (`MADV_DONTDUMP`), and wiped when dropped. Best effort:
/// if the kernel refuses (a small `RLIMIT_MEMLOCK` or working set, other page sizes), the
/// key still works and is still wiped. For the few long-lived keys (the vault's data key
/// and key-encryption key), not for data.
pub struct LockedKey(Box<Page>);

impl LockedKey {
    pub fn new(key: &[u8; KEY_LEN]) -> Self {
        let mut page = Box::new(Page([0u8; PAGE]));
        #[cfg(unix)]
        // SAFETY: the pointer and length describe the page this Box owns, which stays
        // allocated (and so locked) until `drop` unlocks it.
        unsafe {
            let p = page.0.as_mut_ptr().cast::<libc::c_void>();
            libc::mlock(p, PAGE);
            #[cfg(target_os = "linux")]
            libc::madvise(p, PAGE, libc::MADV_DONTDUMP);
        }
        #[cfg(windows)]
        // SAFETY: as above; VirtualLock only pins pages of this process.
        unsafe {
            windows_sys::Win32::System::Memory::VirtualLock(page.0.as_ptr().cast(), PAGE);
        }
        page.0[..KEY_LEN].copy_from_slice(key);
        LockedKey(page)
    }

    pub fn random() -> Self {
        LockedKey::new(&random_key())
    }
}

impl std::ops::Deref for LockedKey {
    type Target = [u8; KEY_LEN];
    fn deref(&self) -> &[u8; KEY_LEN] {
        self.0.0[..KEY_LEN].try_into().expect("a page holds a key")
    }
}

impl Clone for LockedKey {
    fn clone(&self) -> Self {
        LockedKey::new(self)
    }
}

impl Drop for LockedKey {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0.0);
        #[cfg(unix)]
        // SAFETY: the same page `new` locked, still owned by this Box.
        unsafe {
            libc::munlock(self.0.0.as_ptr().cast::<libc::c_void>(), PAGE);
        }
        #[cfg(windows)]
        // SAFETY: the same page `new` locked, still owned by this Box.
        unsafe {
            windows_sys::Win32::System::Memory::VirtualUnlock(self.0.0.as_ptr().cast(), PAGE);
        }
    }
}

impl std::fmt::Debug for LockedKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LockedKey(..)")
    }
}

// ------------------------------------------------------------------ secrets in JSON

/// Serializes into a buffer sized up front and wiped on drop. `serde_json::to_vec` grows
/// its buffer as it goes and leaves the old, unwiped copies of the plaintext behind.
pub fn to_json_zeroizing<T: Serialize + ?Sized>(value: &T) -> Result<Zeroizing<Vec<u8>>> {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0 += b.len();
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    serde_json::to_writer(&mut count, value)?;
    let mut buf = Zeroizing::new(vec![0u8; count.0]);
    let mut rest: &mut [u8] = &mut buf[..];
    // A fixed slice never reallocates; it fails if the second pass came out longer.
    serde_json::to_writer(&mut rest, value)?;
    if !rest.is_empty() {
        return Err(Error::Other("serialization was not deterministic".into()));
    }
    Ok(buf)
}

/// A 32-byte secret key kept in a vault (base64 in JSON), wiped on drop and never
/// printed by `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretKey(Key);

impl SecretKey {
    pub fn random() -> Self {
        SecretKey(random_key())
    }

    pub fn from_key(k: Key) -> Self {
        SecretKey(k)
    }

    pub fn bytes(&self) -> &[u8; KEY_LEN] {
        &self.0
    }
}

impl std::fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretKey(..)")
    }
}

impl Serialize for SecretKey {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let enc = Zeroizing::new(b64(self.0.as_ref()));
        s.serialize_str(&enc)
    }
}

impl<'de> Deserialize<'de> for SecretKey {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct V;
        impl serde::de::Visitor<'_> for V {
            type Value = SecretKey;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a base64 32-byte key")
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> std::result::Result<SecretKey, E> {
                let raw = Zeroizing::new(unb64(v).map_err(|_| E::custom("invalid key"))?);
                key_from_slice(&raw).map(SecretKey).map_err(|_| E::custom("a key must be 32 bytes"))
            }
        }
        d.deserialize_str(V)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_open_roundtrip_and_tamper() {
        let key = random_key();
        let sealed = seal(&key, b"hello", b"aad").unwrap();
        assert_eq!(&open(&key, &sealed, b"aad").unwrap()[..], b"hello");
        assert!(open(&key, &sealed, b"other").is_err());
        let mut bad = sealed.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(open(&key, &bad, b"aad").is_err());
    }

    #[test]
    fn derive_is_deterministic_per_salt() {
        let p = KdfParams::fast();
        assert_eq!(*derive_key("pw", &p).unwrap(), *derive_key("pw", &p).unwrap());
        assert_ne!(*derive_key("pw", &p).unwrap(), *derive_key("pw2", &p).unwrap());
        assert_ne!(*derive_key("pw", &p.resalted()).unwrap(), *derive_key("pw", &p).unwrap());
    }

    #[test]
    fn kdf_bounds_are_enforced_before_running() {
        let ok = KdfParams::fast();
        let cases = [
            KdfParams { m: KDF_MAX_M + 1, ..ok.clone() },
            KdfParams { m: u32::MAX, ..ok.clone() },
            KdfParams { t: 0, ..ok.clone() },
            KdfParams { t: KDF_MAX_T + 1, ..ok.clone() },
            KdfParams { t: u32::MAX, ..ok.clone() },
            KdfParams { p: 0, ..ok.clone() },
            KdfParams { p: KDF_MAX_P + 1, ..ok.clone() },
            KdfParams { alg: "scrypt".into(), ..ok.clone() },
            KdfParams { salt: b64(&[1u8; 4]), ..ok.clone() },
            KdfParams { salt: b64(&[1u8; 65]), ..ok.clone() },
            KdfParams { salt: "not base64!".into(), ..ok.clone() },
        ];
        for c in cases {
            // These would take minutes or gigabytes if they ran.
            assert!(derive_key("pw", &c).is_err(), "{c:?}");
        }
        // The production parameters and the edges of the range pass.
        assert!(KdfParams::recommended().check().is_ok());
        assert!(KdfParams { m: KDF_MAX_M, t: KDF_MAX_T, p: KDF_MAX_P, ..ok.clone() }.check().is_ok());
        assert!(KdfParams { m: KDF_MIN_M, t: 1, p: 1, ..ok }.check().is_ok());
    }

    #[test]
    fn x25519_sealing() {
        let sk = random_key();
        let pk = x25519_public(&sk);
        let sealed = seal_to(&pk, b"data key", b"info", b"aad").unwrap();
        assert_eq!(&open_from(&sk, &sealed, b"info", b"aad").unwrap()[..], b"data key");
        // Wrong secret, info, aad or a flipped bit: nothing opens.
        assert!(open_from(&random_key(), &sealed, b"info", b"aad").is_err());
        assert!(open_from(&sk, &sealed, b"other", b"aad").is_err());
        assert!(open_from(&sk, &sealed, b"info", b"other").is_err());
        let mut bad = sealed.clone();
        bad[3] ^= 1;
        assert!(open_from(&sk, &bad, b"info", b"aad").is_err());
        // Every seal uses a new ephemeral key.
        assert_ne!(seal_to(&pk, b"data key", b"info", b"aad").unwrap()[..32], sealed[..32]);
        // A low-order public key (here the identity point) is refused.
        assert!(seal_to(&[0u8; 32], b"x", b"info", b"aad").is_err());
        let mut one = [0u8; 32];
        one[0] = 1;
        assert!(seal_to(&one, b"x", b"info", b"aad").is_err());
    }

    #[test]
    fn ed25519_signatures() {
        let seed = random_key();
        let pk = ed25519_public(&seed);
        let sig = ed25519_sign(&seed, b"message");
        assert!(ed25519_verify(&pk, b"message", &sig).is_ok());
        assert!(ed25519_verify(&pk, b"messagE", &sig).is_err());
        assert!(ed25519_verify(&ed25519_public(&random_key()), b"message", &sig).is_err());
        assert!(ed25519_verify(&pk, b"message", &sig[..63]).is_err());
    }

    #[test]
    fn transcripts_are_unambiguous() {
        let a = Transcript::new(b"d").str("ab").str("c").finish();
        let b = Transcript::new(b"d").str("a").str("bc").finish();
        assert_ne!(a, b);
        assert_ne!(Transcript::new(b"d1").finish(), Transcript::new(b"d2").finish());
    }

    #[test]
    fn locked_keys() {
        let k = random_key();
        let locked = LockedKey::new(&k);
        assert_eq!(*locked, *k);
        assert_eq!(*locked.clone(), *k);
        assert_eq!(locked.0.0.as_ptr() as usize % PAGE, 0, "a page of its own");
        assert_eq!(format!("{locked:?}"), "LockedKey(..)");
        assert_ne!(*LockedKey::random(), *locked);
    }

    #[test]
    fn json_into_a_presized_buffer() {
        let v = serde_json::json!({ "a": "x\ny", "b": [1, 2, 3], "c": { "d": null } });
        assert_eq!(&to_json_zeroizing(&v).unwrap()[..], serde_json::to_vec(&v).unwrap().as_slice());
        let k = SecretKey::random();
        let json = to_json_zeroizing(&k).unwrap();
        let back: SecretKey = serde_json::from_slice(&json).unwrap();
        assert_eq!(back, k);
        assert_eq!(format!("{k:?}"), "SecretKey(..)");
        assert!(serde_json::from_str::<SecretKey>("\"c2hvcnQ=\"").is_err());
    }
}
