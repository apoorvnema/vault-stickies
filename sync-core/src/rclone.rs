//! rclone's "crypt" format, as the Remotely Save Obsidian plugin writes it
//! with its `rclone-base64` encryption method (through `@fyears/rclone-crypt`):
//!
//! - Keys: scrypt(password, rclone's default salt, N=16384, r=8, p=1) gives
//!   80 bytes: a 32-byte data key, a 32-byte name key and a 16-byte name tweak.
//! - Names: each path segment on its own, PKCS#7-padded to 16 bytes,
//!   encrypted with AES-256 in EME mode (name key, name tweak), written as
//!   unpadded base64url. `Sticky/A.md` becomes `<enc Sticky>/<enc A.md>`, and
//!   the same name always encrypts to the same text.
//! - Contents: `RCLONE\0\0`, a random 24-byte nonce, then the data in 64 KiB
//!   blocks, each sealed with NaCl secretbox (XSalsa20-Poly1305, the 16-byte
//!   tag first), the nonce counting up by one per block.
//!
//! Tested against the vectors in rclone's own `backend/crypt/cipher_test.go`.

use aes::cipher::{generic_array::GenericArray, BlockDecrypt, BlockEncrypt, KeyInit};
use aes::Aes256;
use crypto_secretbox::aead::Aead;
use crypto_secretbox::{Nonce, XSalsa20Poly1305};
use rand::RngCore;
use std::sync::{Arc, Mutex};

use crate::crypto::b64url_encode;
use crate::error::{Result, SyncError};

const DEFAULT_SALT: [u8; 16] = [0xA8, 0x0D, 0xF4, 0x3A, 0x8F, 0xBD, 0x03, 0x08, 0xA7, 0xCA, 0xB8, 0x3E, 0x58, 0x1F, 0x86, 0xB1];
const MAGIC: &[u8; 8] = b"RCLONE\x00\x00";
const NONCE_SIZE: usize = 24;
const HEADER_SIZE: usize = MAGIC.len() + NONCE_SIZE;
const BLOCK_DATA: usize = 64 * 1024;
const TAG: usize = 16;
const BLOCK_SIZE: usize = BLOCK_DATA + TAG;

/// The keys derived from a password. Deriving takes a noticeable moment
/// (scrypt), so [`RcloneKeys::for_password`] keeps the last one.
pub struct RcloneKeys {
    data_key: [u8; 32],
    name_cipher: Aes256,
    name_tweak: [u8; 16],
}

impl std::fmt::Debug for RcloneKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RcloneKeys(..)")
    }
}

static LAST: Mutex<Option<(String, Arc<RcloneKeys>)>> = Mutex::new(None);

impl RcloneKeys {
    pub fn derive(password: &str) -> RcloneKeys {
        let mut key = [0u8; 80];
        if !password.is_empty() {
            let params = scrypt::Params::new(14, 8, 1, 32).expect("valid scrypt params");
            scrypt::scrypt(password.as_bytes(), &DEFAULT_SALT, &params, &mut key).expect("80-byte output");
        }
        let mut data_key = [0u8; 32];
        let mut name_key = [0u8; 32];
        let mut name_tweak = [0u8; 16];
        data_key.copy_from_slice(&key[..32]);
        name_key.copy_from_slice(&key[32..64]);
        name_tweak.copy_from_slice(&key[64..]);
        RcloneKeys { data_key, name_cipher: Aes256::new(GenericArray::from_slice(&name_key)), name_tweak }
    }

    /// Like [`derive`](Self::derive), reusing the keys of the last password asked for.
    pub fn for_password(password: &str) -> Arc<RcloneKeys> {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((p, k)) = last.as_ref() {
            if p == password {
                return k.clone();
            }
        }
        let k = Arc::new(Self::derive(password));
        *last = Some((password.to_string(), k.clone()));
        k
    }

    // ------------------------------------------------------------ names

    fn encrypt_segment(&self, segment: &str) -> String {
        if segment.is_empty() {
            return String::new();
        }
        let mut padded = segment.as_bytes().to_vec();
        let pad = 16 - padded.len() % 16;
        padded.extend(std::iter::repeat(pad as u8).take(pad));
        b64url_encode(&eme(&self.name_cipher, &self.name_tweak, &padded, true))
    }

    fn decrypt_segment(&self, segment: &str) -> Result<String> {
        if segment.is_empty() {
            return Ok(String::new());
        }
        let bad = |why: &str| SyncError::Decrypt(format!("bad rclone name: {why}"));
        let raw = crate::crypto::b64url_decode(segment).map_err(|_| bad("not base64url"))?;
        if raw.is_empty() || raw.len() % 16 != 0 {
            return Err(bad("wrong length"));
        }
        let mut plain = eme(&self.name_cipher, &self.name_tweak, &raw, false);
        let pad = *plain.last().unwrap_or(&0) as usize;
        if pad == 0 || pad > 16 || pad > plain.len() || !plain[plain.len() - pad..].iter().all(|&b| b as usize == pad) {
            return Err(bad("wrong password?"));
        }
        plain.truncate(plain.len() - pad);
        let s = String::from_utf8(plain).map_err(|_| bad("not UTF-8"))?;
        if s.chars().any(|c| c.is_control()) {
            return Err(bad("control characters"));
        }
        Ok(s)
    }

    /// Encrypts a vault path, one segment at a time (`a/b/` keeps its slashes).
    pub fn encrypt_name(&self, path: &str) -> String {
        path.split('/').map(|s| self.encrypt_segment(s)).collect::<Vec<_>>().join("/")
    }

    pub fn decrypt_name(&self, name: &str) -> Result<String> {
        Ok(name.split('/').map(|s| self.decrypt_segment(s)).collect::<Result<Vec<_>>>()?.join("/"))
    }

    // ------------------------------------------------------------ contents

    pub fn encrypt(&self, data: &[u8]) -> Vec<u8> {
        let mut nonce = [0u8; NONCE_SIZE];
        rand::thread_rng().fill_bytes(&mut nonce);
        self.encrypt_with_nonce(data, nonce)
    }

    fn encrypt_with_nonce(&self, data: &[u8], mut nonce: [u8; NONCE_SIZE]) -> Vec<u8> {
        let cipher = XSalsa20Poly1305::new(GenericArray::from_slice(&self.data_key));
        let mut out = Vec::with_capacity(encrypted_size(data.len()));
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&nonce);
        for chunk in data.chunks(BLOCK_DATA) {
            let sealed = cipher.encrypt(Nonce::from_slice(&nonce), chunk).expect("secretbox seal");
            out.extend_from_slice(&sealed);
            increment(&mut nonce);
        }
        out
    }

    pub fn decrypt(&self, data: &[u8]) -> Result<Vec<u8>> {
        if data.len() < HEADER_SIZE {
            return Err(SyncError::Decrypt("file is too short to be encrypted".into()));
        }
        if &data[..MAGIC.len()] != MAGIC {
            return Err(SyncError::Decrypt("not an rclone-encrypted file".into()));
        }
        let mut nonce = [0u8; NONCE_SIZE];
        nonce.copy_from_slice(&data[MAGIC.len()..HEADER_SIZE]);
        let cipher = XSalsa20Poly1305::new(GenericArray::from_slice(&self.data_key));
        let mut out = Vec::with_capacity(data.len());
        for block in data[HEADER_SIZE..].chunks(BLOCK_SIZE) {
            if block.len() <= TAG {
                return Err(SyncError::Decrypt("file has a truncated block".into()));
            }
            let plain = cipher
                .decrypt(Nonce::from_slice(&nonce), block)
                .map_err(|_| SyncError::Decrypt("authentication failed (wrong password or corrupt data)".into()))?;
            out.extend_from_slice(&plain);
            increment(&mut nonce);
        }
        Ok(out)
    }
}

/// The size of `n` bytes once encrypted.
pub fn encrypted_size(n: usize) -> usize {
    let blocks = n.div_ceil(BLOCK_DATA);
    HEADER_SIZE + n + blocks * TAG
}

/// Adds one to the nonce, little-endian, as rclone does.
fn increment(n: &mut [u8; NONCE_SIZE]) {
    for b in n.iter_mut() {
        let (v, carry) = b.overflowing_add(1);
        *b = v;
        if !carry {
            break;
        }
    }
}

// ---------------------------------------------------------------- EME

fn mult_by_two(x: &mut [u8; 16]) {
    let mut out = [0u8; 16];
    out[0] = x[0].wrapping_mul(2);
    if x[15] >= 128 {
        out[0] ^= 135;
    }
    for j in 1..16 {
        out[j] = x[j].wrapping_mul(2);
        if x[j - 1] >= 128 {
            out[j] = out[j].wrapping_add(1);
        }
    }
    *x = out;
}

fn xor_into(out: &mut [u8], a: &[u8]) {
    for (o, v) in out.iter_mut().zip(a) {
        *o ^= v;
    }
}

fn aes_block(bc: &Aes256, block: &mut [u8], encrypt: bool) {
    let b = GenericArray::from_mut_slice(block);
    if encrypt {
        bc.encrypt_block(b);
    } else {
        bc.decrypt_block(b);
    }
}

/// EME (ECB-Mix-ECB), the wide-block mode rclone uses for names
/// (github.com/rfjakob/eme). `data` is a whole number of 16-byte blocks.
fn eme(bc: &Aes256, tweak: &[u8; 16], data: &[u8], encrypt: bool) -> Vec<u8> {
    let m = data.len() / 16;
    // L table: L0 = 2 * AES-enc(K; 0), then doubling.
    let mut l = [0u8; 16];
    aes_block(bc, &mut l, true);
    let mut table = Vec::with_capacity(m);
    for _ in 0..m {
        mult_by_two(&mut l);
        table.push(l);
    }

    let mut c = data.to_vec();
    for j in 0..m {
        let blk = &mut c[j * 16..(j + 1) * 16];
        xor_into(blk, &table[j]);
        aes_block(bc, blk, encrypt);
    }
    let mut mp = [0u8; 16];
    mp.copy_from_slice(&c[..16]);
    xor_into(&mut mp, tweak);
    for j in 1..m {
        xor_into(&mut mp, &c[j * 16..(j + 1) * 16]);
    }
    let mut mc = mp;
    aes_block(bc, &mut mc, encrypt);
    let mut mm = mp;
    xor_into(&mut mm, &mc);
    for j in 1..m {
        mult_by_two(&mut mm);
        xor_into(&mut c[j * 16..(j + 1) * 16], &mm);
    }
    let mut ccc1 = mc;
    xor_into(&mut ccc1, tweak);
    for j in 1..m {
        xor_into(&mut ccc1, &c[j * 16..(j + 1) * 16]);
    }
    c[..16].copy_from_slice(&ccc1);
    for j in 0..m {
        let blk = &mut c[j * 16..(j + 1) * 16];
        aes_block(bc, blk, encrypt);
        xor_into(blk, &table[j]);
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    // From rclone's backend/crypt/cipher_test.go (zero keys: empty password).
    #[test]
    fn segments_match_rclone() {
        let k = RcloneKeys::derive("");
        for (plain, enc) in [
            ("1", "yBxRX25ypgUVyj8MSxJnFw"),
            ("12", "qQUDHOGN_jVdLIMQzYrhvA"),
            ("123", "1CxFf2Mti1xIPYlGruDh-A"),
            ("12345678901", "iEyP_3BZR6vvv_2WM6NbZw"),
            ("123456789012345", "c5Vh1kTd8WtIajmFEtz2dA"),
            ("1234567890123456", "tKa5gfvTzW4d-2bMtqYgdf5Rz-k2ZqViW6HfjbIZ6cE"),
        ] {
            assert_eq!(k.encrypt_name(plain), enc, "{plain}");
            assert_eq!(k.decrypt_name(enc).unwrap(), plain);
        }
        assert_eq!(k.encrypt_name("1/12/123"), "yBxRX25ypgUVyj8MSxJnFw/qQUDHOGN_jVdLIMQzYrhvA/1CxFf2Mti1xIPYlGruDh-A");
        assert_eq!(k.decrypt_name("yBxRX25ypgUVyj8MSxJnFw/qQUDHOGN_jVdLIMQzYrhvA/").unwrap(), "1/12/");
        assert!(k.decrypt_name("not-a-real-name").is_err());
    }

    #[test]
    fn keys_match_rclone() {
        let k = RcloneKeys::derive("potato");
        assert_eq!(
            k.data_key,
            [0x74, 0x55, 0xC7, 0x1A, 0xB1, 0x7C, 0x86, 0x5B, 0x84, 0x71, 0xF4, 0x7B, 0x79, 0xAC, 0xB0, 0x7E, 0xB3, 0x1D, 0x56, 0x78, 0xB8, 0x0C, 0x7E, 0x2E, 0xAF, 0x4F, 0xC8, 0x06, 0x6A, 0x9E, 0xE4, 0x68]
        );
        assert_eq!(k.name_tweak, [0xC1, 0x8D, 0x59, 0x32, 0xF5, 0x5B, 0x28, 0x28, 0xC5, 0xE1, 0xE8, 0x72, 0x15, 0x52, 0x03, 0x10]);
        // A real password: names round-trip and differ from the zero-key ones.
        let n = k.encrypt_name("Sticky/Groceries – list.md");
        assert_eq!(k.decrypt_name(&n).unwrap(), "Sticky/Groceries – list.md");
        assert!(RcloneKeys::derive("Potato").decrypt_name(&n).is_err());
    }

    #[test]
    fn contents_match_rclone() {
        let k = RcloneKeys::derive("");
        let nonce: [u8; 24] = std::array::from_fn(|i| i as u8 + 1);
        let header: Vec<u8> = [&MAGIC[..], &nonce[..]].concat();
        assert_eq!(k.encrypt_with_nonce(&[], nonce), header);
        let file1: Vec<u8> = [&header[..], &[0x09, 0x5b, 0x44, 0x6c, 0xd6, 0x23, 0x7b, 0xbc, 0xb0, 0x8d, 0x09, 0xfb, 0x52, 0x4c, 0xe5, 0x65, 0xAA][..]].concat();
        assert_eq!(k.encrypt_with_nonce(&[1], nonce), file1);
        let file16: Vec<u8> = [
            &header[..],
            &[
                0xb9, 0xc4, 0x55, 0x2a, 0x27, 0x10, 0x06, 0x29, 0x18, 0x96, 0x0a, 0x3e, 0x60, 0x8c, 0x29, 0xb9, 0xaa, 0x8a, 0x5e, 0x1e, 0x16, 0x5b, 0x6d, 0x07,
                0x5d, 0xe4, 0xe9, 0xbb, 0x36, 0x7f, 0xd6, 0xd4,
            ][..],
        ]
        .concat();
        let sixteen: Vec<u8> = (1..=16).collect();
        assert_eq!(k.encrypt_with_nonce(&sixteen, nonce), file16);
        assert_eq!(k.decrypt(&file16).unwrap(), sixteen);
        assert_eq!(k.decrypt(&header).unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn large_files_and_wrong_password() {
        let k = RcloneKeys::derive("pw");
        let data: Vec<u8> = (0..(BLOCK_DATA * 2 + 100)).map(|i| (i % 251) as u8).collect();
        let enc = k.encrypt(&data);
        assert_eq!(enc.len(), encrypted_size(data.len()));
        assert_eq!(k.decrypt(&enc).unwrap(), data);
        assert!(RcloneKeys::derive("nope").decrypt(&enc).is_err());
        assert!(k.decrypt(b"RCLONE\x00\x00short").is_err());
        let mut n = [0xffu8; 24];
        n[2] = 7;
        increment(&mut n);
        assert_eq!(&n[..3], &[0, 0, 8]);
    }
}
