//! What this device remembers about the last sync: per note, the content
//! hash and text both sides agreed on (the base of a three-way merge) and
//! the remote object it matched. Kept as a JSON file outside the notes folder.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::Result;

/// Notes larger than this keep no base text (they still sync, but a
/// conflicting edit makes a conflict copy instead of a merge).
pub const MAX_BASE_TEXT: usize = 256 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FileState {
    pub hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    pub local_mtime: i64,
    pub local_size: u64,
    /// The remote object's key (the encrypted name when encrypted).
    pub remote_key: String,
    /// The remote object's fingerprint (ETag, or time and size).
    pub remote_fp: String,
    /// Earlier contents this folder had (short hashes, newest last), so
    /// another route can tell an old copy from a new one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seen: Vec<String>,
}

/// How many earlier contents [`FileState::seen`] keeps.
pub const SEEN_KEEP: usize = 16;

pub fn short(hash: &str) -> &str {
    &hash[..hash.len().min(16)]
}

impl FileState {
    /// True if this folder had content with `hash` (now or earlier).
    pub fn had(&self, hash: &str) -> bool {
        self.hash == hash || self.seen.iter().any(|s| s == short(hash))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SyncState {
    #[serde(default)]
    pub files: BTreeMap<String, FileState>,
    /// Encrypted remote name -> vault path, so names are decrypted once.
    #[serde(default)]
    pub names: BTreeMap<String, String>,
    /// Fingerprint of the change marker when we last looked.
    #[serde(default)]
    pub rev_fp: Option<String>,
    /// The change marker's remote key (encrypted name when encrypted).
    #[serde(default)]
    pub rev_key: Option<String>,
    /// Identity of the remote this state belongs to; a different one resets it.
    #[serde(default)]
    pub remote_id: String,
    #[serde(default)]
    pub last_sync: Option<i64>,
    /// Notes this route saw deleted: name -> hash of the content that went,
    /// and when. Another route syncing the same folder reads it, so a note
    /// deleted while syncing one way isn't brought back by the other.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub gone: BTreeMap<String, Gone>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Gone {
    pub hash: String,
    pub at: i64,
}

/// How long a deletion is remembered for the other route.
pub const GONE_KEEP_MS: i64 = 90 * 24 * 3600 * 1000;

impl SyncState {
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read(path) {
            Ok(b) => Ok(serde_json::from_slice(&b).unwrap_or_default()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p)?;
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).unwrap())?;
        std::fs::rename(tmp, path)?;
        Ok(())
    }
}

pub fn hash(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

pub fn base_text(data: &[u8]) -> Option<String> {
    if data.len() > MAX_BASE_TEXT {
        return None;
    }
    String::from_utf8(data.to_vec()).ok()
}
