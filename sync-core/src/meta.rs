//! The Remotely Sync plugin's `_remotely-secure-metadata-on-remote.json`
//! (`src/metadataOnRemote.ts`). It holds the deletion history that stops a
//! device from re-uploading a file another device deleted. The payload is
//! JSON, base64url-encoded and reversed, wrapped in `{readme, d}`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::crypto::{b64url_decode, b64url_encode};
use crate::error::{Result, SyncError};

pub const METADATA_FILE: &str = "_remotely-secure-metadata-on-remote.json";
pub const METADATA_FILE2: &str = "_remotely-secure-metadata-on-remote.bin";
const README: &str = "Do NOT edit or delete the file manually. This file is for the plugin remotely-sync to store some necessary meta data on the remote services. Its content is slightly obfuscated.";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Deletion {
    pub key: String,
    #[serde(rename = "actionWhen")]
    pub action_when: i64,
}

/// The decoded metadata. Unknown fields are kept so a rewrite loses nothing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RemoteMetadata {
    pub deletions: Vec<Deletion>,
    pub extra: Map<String, Value>,
}

impl RemoteMetadata {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let outer: Value = serde_json::from_slice(bytes)
            .map_err(|e| SyncError::BadRemoteData(format!("metadata file is not JSON: {e}")))?;
        let d = outer
            .get("d")
            .and_then(Value::as_str)
            .ok_or_else(|| SyncError::BadRemoteData("metadata file has no \"d\" field".into()))?;
        let reversed: String = d.chars().rev().collect();
        let inner = b64url_decode(&reversed)?;
        let mut map: Map<String, Value> = serde_json::from_slice(&inner)
            .map_err(|e| SyncError::BadRemoteData(format!("metadata payload is not JSON: {e}")))?;
        let deletions = match map.remove("deletions") {
            Some(v) => serde_json::from_value(v)
                .map_err(|e| SyncError::BadRemoteData(format!("bad deletions list: {e}")))?,
            None => Vec::new(),
        };
        Ok(RemoteMetadata { deletions, extra: map })
    }

    pub fn serialize(&self, now_ms: i64) -> Vec<u8> {
        let mut map = self.extra.clone();
        map.insert("generatedWhen".into(), Value::from(now_ms));
        map.insert("deletions".into(), serde_json::to_value(&self.deletions).unwrap());
        let payload = serde_json::to_vec(&Value::Object(map)).unwrap();
        let d: String = b64url_encode(&payload).chars().rev().collect();
        let outer = serde_json::json!({ "readme": README, "d": d });
        serde_json::to_vec_pretty(&outer).unwrap()
    }

    /// Records a deletion, keeping the latest time per key.
    pub fn record_deletion(&mut self, key: &str, when: i64) {
        if let Some(d) = self.deletions.iter_mut().find(|d| d.key == key) {
            d.action_when = d.action_when.max(when);
        } else {
            self.deletions.push(Deletion { key: key.to_string(), action_when: when });
        }
    }

    pub fn deletion_time(&self, key: &str) -> Option<i64> {
        self.deletions.iter().filter(|d| d.key == key).map(|d| d.action_when).max()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_keeps_extra_fields() {
        let mut m = RemoteMetadata::default();
        m.extra.insert("version".into(), Value::from("20220220"));
        m.record_deletion("Sticky/a.md", 10);
        m.record_deletion("Sticky/a.md", 5);
        m.record_deletion("Sticky/b.md", 7);
        let back = RemoteMetadata::parse(&m.serialize(99)).unwrap();
        assert_eq!(back.deletion_time("Sticky/a.md"), Some(10));
        assert_eq!(back.deletions.len(), 2);
        assert_eq!(back.extra.get("version"), Some(&Value::from("20220220")));
        assert_eq!(back.extra.get("generatedWhen"), Some(&Value::from(99)));
    }
}
