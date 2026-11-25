//! Small, audited building blocks: Argon2id for passwords, XChaCha20-Poly1305 for data.

use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::error::{Error, Result};

pub const KEY_LEN: usize = 32;
pub const NONCE_LEN: usize = 24;
pub type Key = Zeroizing<[u8; KEY_LEN]>;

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
}

pub fn derive_key(password: &str, params: &KdfParams) -> Result<Key> {
    if params.alg != "argon2id" {
        return Err(Error::Invalid(format!("unsupported KDF {}", params.alg)));
    }
    if params.m < 8 * 1024 && !cfg!(test) {
        return Err(Error::Invalid("KDF parameters are too weak".into()));
    }
    let salt = unb64(&params.salt)?;
    let p = Params::new(params.m, params.t, params.p, Some(KEY_LEN)).map_err(|_| Error::Crypto)?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, p);
    let mut out = Zeroizing::new([0u8; KEY_LEN]);
    argon.hash_password_into(password.as_bytes(), &salt, out.as_mut()).map_err(|_| Error::Crypto)?;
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

pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::Digest;
    let d = sha2::Sha256::digest(data);
    d.iter().map(|b| format!("{b:02x}")).collect()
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
    }
}
