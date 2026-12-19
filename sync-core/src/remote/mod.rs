//! Storage backends. Keys are object names relative to the remote's root as
//! the Remotely Sync plugin lays them out: the vault path (`Sticky/Note.md`)
//! when unencrypted, or the encrypted name when a password is set. A key that
//! ends in `/` is a folder.

pub mod folder;
pub mod memory;
pub mod s3;
pub mod webdav;

use crate::error::Result;

#[derive(Debug, Clone, PartialEq)]
pub struct RemoteEntry {
    pub key: String,
    pub size: u64,
    /// Milliseconds since the epoch.
    pub mtime: i64,
    pub etag: Option<String>,
}

impl RemoteEntry {
    pub fn is_folder(&self) -> bool {
        self.key.ends_with('/')
    }

    /// What tells two versions of a remote object apart.
    pub fn fingerprint(&self) -> String {
        match &self.etag {
            Some(e) if !e.is_empty() => format!("etag:{}", e.trim_matches('"')),
            _ => format!("mt:{}:{}", self.mtime, self.size),
        }
    }
}

pub trait Remote: Send + Sync {
    /// Lists objects whose key starts with `prefix`, at any depth. An empty
    /// prefix lists everything. A missing folder lists as empty.
    fn list(&self, prefix: &str) -> Result<Vec<RemoteEntry>>;
    fn stat(&self, key: &str) -> Result<Option<RemoteEntry>>;
    fn get(&self, key: &str) -> Result<Vec<u8>>;
    /// Writes an object, creating parent folders where the backend has them.
    /// `mtime` is the local file's time, stored where the backend allows
    /// (S3 `modification_time` metadata, as the plugin does).
    fn put(&self, key: &str, data: &[u8], mtime: i64) -> Result<RemoteEntry>;
    /// Deletes an object. Deleting a missing one is not an error.
    fn delete(&self, key: &str) -> Result<()>;
}

/// Percent-encodes one path segment (RFC 3986 unreserved characters stay).
pub(crate) fn encode_segment(s: &str) -> String {
    const SET: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'~');
    percent_encoding::utf8_percent_encode(s, SET).to_string()
}

pub(crate) fn encode_path(path: &str) -> String {
    path.split('/').map(encode_segment).collect::<Vec<_>>().join("/")
}

pub(crate) fn http_err(e: ureq::Error, what: &str) -> crate::error::SyncError {
    use crate::error::SyncError;
    match e {
        ureq::Error::Status(status, _) => SyncError::Http { status, what: what.to_string() },
        ureq::Error::Transport(t) => SyncError::Network(t.to_string()),
    }
}

pub(crate) fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(60))
        .build()
}
