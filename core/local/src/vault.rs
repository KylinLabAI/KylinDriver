//! Privacy lock: Argon2id + AES-256-GCM envelope (tech_design.md §3.7).
//!
//! Envelope v1 layout: `scheme(1) | salt(16) | nonce(12) | ciphertext`.
//! The logical path is the AEAD associated data, so moving a sealed blob to a
//! different path makes opening fail.

use crate::error::{KdError, Result};
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use argon2::{Algorithm, Argon2, Params, Version};
use rand::RngCore;

pub const SCHEME_V1: u8 = 0x01;
pub const SALT_LEN: usize = 16;
pub const NONCE_LEN: usize = 12;
pub const KEY_LEN: usize = 32;
pub const HEADER_LEN: usize = 1 + SALT_LEN + NONCE_LEN;

/// Argon2id parameters recorded by scheme v1.
const ARGON_MEM_KIB: u32 = 64 * 1024;
const ARGON_ITERS: u32 = 3;
const ARGON_LANES: u32 = 1;

pub struct VaultKey([u8; KEY_LEN]);

impl VaultKey {
    pub fn as_bytes(&self) -> &[u8; KEY_LEN] {
        &self.0
    }
}

/// Derive the AES key from a passphrase and the per-provider salt.
pub fn derive_key(passphrase: &str, salt: &[u8]) -> Result<VaultKey> {
    if salt.len() != SALT_LEN {
        return Err(KdError::vault("vault salt must be 16 bytes"));
    }
    let params = Params::new(ARGON_MEM_KIB, ARGON_ITERS, ARGON_LANES, Some(KEY_LEN))
        .map_err(|err| KdError::vault(format!("argon2 params: {err}")))?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut out = [0u8; KEY_LEN];
    argon
        .hash_password_into(passphrase.as_bytes(), salt, &mut out)
        .map_err(|err| KdError::vault(format!("argon2: {err}")))?;
    Ok(VaultKey(out))
}

pub fn new_salt() -> Vec<u8> {
    let mut salt = vec![0u8; SALT_LEN];
    rand::thread_rng().fill_bytes(&mut salt);
    salt
}

/// An unlocked vault bound to one provider salt.
pub struct Vault {
    key: VaultKey,
    salt: Vec<u8>,
}

impl Vault {
    pub fn unlock(passphrase: &str, salt: &[u8]) -> Result<Vault> {
        let key = derive_key(passphrase, salt)?;
        Ok(Vault {
            key,
            salt: salt.to_vec(),
        })
    }

    pub fn salt(&self) -> &[u8] {
        &self.salt
    }

    /// Seal plaintext for one logical path. A fresh nonce is generated per call.
    pub fn seal(&self, path: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
        let mut nonce_bytes = [0u8; NONCE_LEN];
        rand::thread_rng().fill_bytes(&mut nonce_bytes);

        let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(self.key.as_bytes()));
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: plaintext,
                    aad: path.as_bytes(),
                },
            )
            .map_err(|_| KdError::vault("seal failed"))?;

        let mut out = Vec::with_capacity(HEADER_LEN + ciphertext.len());
        out.push(SCHEME_V1);
        out.extend_from_slice(&self.salt);
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }

    /// Open a sealed envelope for one logical path.
    pub fn open(&self, path: &str, envelope: &[u8]) -> Result<Vec<u8>> {
        if envelope.len() < HEADER_LEN + 16 {
            return Err(KdError::vault("envelope is truncated"));
        }
        if envelope[0] != SCHEME_V1 {
            return Err(KdError::vault(format!(
                "unsupported vault scheme 0x{:02x}",
                envelope[0]
            )));
        }
        let salt = &envelope[1..1 + SALT_LEN];
        if salt != self.salt.as_slice() {
            return Err(KdError::vault("vault salt mismatch"));
        }
        let nonce = &envelope[1 + SALT_LEN..HEADER_LEN];
        let ciphertext = &envelope[HEADER_LEN..];

        let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(self.key.as_bytes()));
        cipher
            .decrypt(
                Nonce::from_slice(nonce),
                Payload {
                    msg: ciphertext,
                    aad: path.as_bytes(),
                },
            )
            .map_err(|_| KdError::vault("wrong passphrase or corrupted envelope"))
    }
}

/// True when bytes look like a vault envelope (scheme byte + minimum length).
pub fn is_envelope(bytes: &[u8]) -> bool {
    bytes.len() >= HEADER_LEN + 16 && bytes[0] == SCHEME_V1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vault() -> Vault {
        let salt = new_salt();
        Vault::unlock("correct horse battery staple", &salt).unwrap()
    }

    #[test]
    fn roundtrip_is_byte_identical() {
        let v = vault();
        let plaintext = b"hello, kylindriver";
        let sealed = v.seal("notes/a.txt", plaintext).unwrap();
        assert!(is_envelope(&sealed));
        assert_ne!(&sealed[HEADER_LEN..], plaintext);
        let opened = v.open("notes/a.txt", &sealed).unwrap();
        assert_eq!(opened, plaintext);
    }

    #[test]
    fn fresh_nonce_per_seal() {
        let v = vault();
        let a = v.seal("a.txt", b"same").unwrap();
        let b = v.seal("a.txt", b"same").unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn wrong_passphrase_fails() {
        let salt = new_salt();
        let sealed = Vault::unlock("right", &salt)
            .unwrap()
            .seal("a", b"x")
            .unwrap();
        let wrong = Vault::unlock("wrong", &salt).unwrap();
        assert_eq!(
            wrong.open("a", &sealed).unwrap_err().code,
            crate::error::KdCode::Vault
        );
    }

    #[test]
    fn bit_flip_fails() {
        let v = vault();
        let mut sealed = v.seal("a", b"payload").unwrap();
        let last = sealed.len() - 1;
        sealed[last] ^= 0x01;
        assert_eq!(
            v.open("a", &sealed).unwrap_err().code,
            crate::error::KdCode::Vault
        );
    }

    #[test]
    fn aad_mismatch_fails() {
        let v = vault();
        let sealed = v.seal("a.txt", b"payload").unwrap();
        assert_eq!(
            v.open("b.txt", &sealed).unwrap_err().code,
            crate::error::KdCode::Vault
        );
    }

    #[test]
    fn salt_mismatch_fails() {
        let sealed = vault().seal("a", b"payload").unwrap();
        let other = Vault::unlock("correct horse battery staple", &new_salt()).unwrap();
        assert_eq!(
            other.open("a", &sealed).unwrap_err().code,
            crate::error::KdCode::Vault
        );
    }

    #[test]
    fn truncated_and_unknown_scheme_fail() {
        let v = vault();
        assert!(v.open("a", &[SCHEME_V1, 0, 0]).is_err());
        let mut sealed = v.seal("a", b"payload").unwrap();
        sealed[0] = 0x7f;
        assert!(v.open("a", &sealed).is_err());
    }
}
