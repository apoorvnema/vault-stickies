//! Encryption that matches the Remotely Sync plugin byte for byte
//! (`src/encrypt.ts`): PBKDF2-HMAC-SHA256 (20 000 rounds, 16-byte random salt)
//! derives a 256-bit key, AES-256-GCM with a 12-byte random IV encrypts, and
//! the output is `salt | iv | ciphertext+tag`. Remote file names are the whole
//! vault path encrypted this way and written as unpadded base64url.

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::alphabet;
use base64::engine::{general_purpose::GeneralPurpose, DecodePaddingMode, GeneralPurposeConfig};
use base64::Engine;
use rand::RngCore;
use sha2::Sha256;

use crate::error::{Result, SyncError};

pub const DEFAULT_ROUNDS: u32 = 20_000;
const SALT: usize = 16;
const IV: usize = 12;

/// Unpadded base64url that also accepts padding when decoding (rfc4648 "loose").
const B64URL: GeneralPurpose = GeneralPurpose::new(
    &alphabet::URL_SAFE,
    GeneralPurposeConfig::new()
        .with_encode_padding(false)
        .with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

fn derive_key(password: &str, salt: &[u8], rounds: u32) -> [u8; 32] {
    let mut key = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(password.as_bytes(), salt, rounds, &mut key);
    key
}

pub fn encrypt_with_rounds(data: &[u8], password: &str, rounds: u32) -> Vec<u8> {
    let mut salt = [0u8; SALT];
    let mut iv = [0u8; IV];
    rand::thread_rng().fill_bytes(&mut salt);
    rand::thread_rng().fill_bytes(&mut iv);
    let key = derive_key(password, &salt, rounds);
    let cipher = Aes256Gcm::new_from_slice(&key).expect("32-byte key");
    let ct = cipher.encrypt(Nonce::from_slice(&iv), data).expect("AES-GCM encrypt");
    let mut out = Vec::with_capacity(SALT + IV + ct.len());
    out.extend_from_slice(&salt);
    out.extend_from_slice(&iv);
    out.extend_from_slice(&ct);
    out
}

pub fn decrypt_with_rounds(data: &[u8], password: &str, rounds: u32) -> Result<Vec<u8>> {
    if data.len() < SALT + IV + 16 {
        return Err(SyncError::Decrypt("too short".into()));
    }
    let (salt, rest) = data.split_at(SALT);
    let (iv, ct) = rest.split_at(IV);
    let key = derive_key(password, salt, rounds);
    let cipher = Aes256Gcm::new_from_slice(&key).expect("32-byte key");
    cipher
        .decrypt(Nonce::from_slice(iv), ct)
        .map_err(|_| SyncError::Decrypt("authentication failed (wrong password or corrupt data)".into()))
}

pub fn encrypt(data: &[u8], password: &str) -> Vec<u8> {
    encrypt_with_rounds(data, password, DEFAULT_ROUNDS)
}

pub fn decrypt(data: &[u8], password: &str) -> Result<Vec<u8>> {
    decrypt_with_rounds(data, password, DEFAULT_ROUNDS)
}

/// Encrypts a vault path into a remote object name.
pub fn encrypt_name(path: &str, password: &str) -> String {
    B64URL.encode(encrypt(path.as_bytes(), password))
}

/// Decrypts a remote object name back into a vault path.
pub fn decrypt_name(name: &str, password: &str) -> Result<String> {
    let raw = B64URL
        .decode(name.trim_end_matches('/').trim_end_matches('='))
        .map_err(|e| SyncError::Decrypt(format!("not base64url: {e}")))?;
    let plain = decrypt(&raw, password)?;
    String::from_utf8(plain).map_err(|_| SyncError::Decrypt("name is not UTF-8".into()))
}

/// The encryption methods of the Remotely Save / Remotely Sync plugins.
pub const METHOD_OPENSSL: &str = "openssl-base64";
pub const METHOD_RCLONE: &str = "rclone-base64";

/// How a remote's files and names are encrypted: not at all, the way
/// Remotely Sync (and Remotely Save's `openssl-base64`) does, or rclone's
/// crypt format (Remotely Save's `rclone-base64`).
#[derive(Clone, Debug)]
pub enum Cipher {
    Plain,
    Openssl(String),
    Rclone(std::sync::Arc<crate::rclone::RcloneKeys>),
}

impl Cipher {
    /// `method` is the plugin's `encryptionMethod`; empty or unknown means `openssl-base64`.
    pub fn new(password: &str, method: &str) -> Cipher {
        if password.is_empty() {
            Cipher::Plain
        } else if method == METHOD_RCLONE {
            Cipher::Rclone(crate::rclone::RcloneKeys::for_password(password))
        } else {
            Cipher::Openssl(password.to_string())
        }
    }

    pub fn encrypted(&self) -> bool {
        !matches!(self, Cipher::Plain)
    }

    /// rclone names a path segment by segment, the same way every time, so a
    /// folder can be listed by its encrypted name.
    pub fn is_rclone(&self) -> bool {
        matches!(self, Cipher::Rclone(_))
    }

    pub fn encrypt(&self, data: &[u8]) -> Vec<u8> {
        match self {
            Cipher::Plain => data.to_vec(),
            Cipher::Openssl(p) => encrypt(data, p),
            Cipher::Rclone(k) => k.encrypt(data),
        }
    }

    pub fn decrypt(&self, data: &[u8]) -> Result<Vec<u8>> {
        match self {
            Cipher::Plain => Ok(data.to_vec()),
            Cipher::Openssl(p) => decrypt(data, p),
            Cipher::Rclone(k) => k.decrypt(data),
        }
    }

    pub fn encrypt_name(&self, path: &str) -> String {
        match self {
            Cipher::Plain => path.to_string(),
            Cipher::Openssl(p) => encrypt_name(path, p),
            Cipher::Rclone(k) => k.encrypt_name(path),
        }
    }

    pub fn decrypt_name(&self, name: &str) -> Result<String> {
        match self {
            Cipher::Plain => Ok(name.to_string()),
            Cipher::Openssl(p) => decrypt_name(name, p),
            Cipher::Rclone(k) => k.decrypt_name(name),
        }
    }
}

pub(crate) fn b64url_encode(data: &[u8]) -> String {
    B64URL.encode(data)
}

pub(crate) fn b64url_decode(s: &str) -> Result<Vec<u8>> {
    B64URL.decode(s.trim_end_matches('=')).map_err(|e| SyncError::BadRemoteData(format!("not base64url: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_layout() {
        let enc = encrypt(b"hello", "pw");
        // salt + iv + plaintext + 16-byte tag, as getSizeFromOrigToEnc says
        assert_eq!(enc.len(), 5 + 16 + 16 + 12);
        assert_eq!(decrypt(&enc, "pw").unwrap(), b"hello");
        assert!(matches!(decrypt(&enc, "other"), Err(SyncError::Decrypt(_))));
    }

    #[test]
    fn names_are_random_but_decrypt() {
        let a = encrypt_name("Sticky/Groceries.md", "pw");
        let b = encrypt_name("Sticky/Groceries.md", "pw");
        assert_ne!(a, b);
        assert!(!a.contains('=') && !a.contains('+') && !a.contains('/'));
        assert_eq!(decrypt_name(&a, "pw").unwrap(), "Sticky/Groceries.md");
        assert_eq!(decrypt_name(&format!("{b}=="), "pw").unwrap(), "Sticky/Groceries.md");
    }
}
