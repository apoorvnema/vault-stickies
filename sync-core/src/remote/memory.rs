//! An in-memory remote, for tests and as a reference for the trait's rules.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use super::{Remote, RemoteEntry};
use crate::error::{Result, SyncError};

#[derive(Default)]
pub struct MemoryRemote {
    objects: Mutex<BTreeMap<String, (Vec<u8>, RemoteEntry)>>,
    counter: AtomicU64,
    no_etags: bool,
}

impl MemoryRemote {
    pub fn new() -> Self {
        Self::default()
    }

    /// A remote whose entries carry no ETag, like some WebDAV servers.
    pub fn without_etags() -> Self {
        MemoryRemote { no_etags: true, ..Default::default() }
    }

    pub fn keys(&self) -> Vec<String> {
        self.objects.lock().unwrap().keys().cloned().collect()
    }

    pub fn raw(&self, key: &str) -> Option<Vec<u8>> {
        self.objects.lock().unwrap().get(key).map(|(d, _)| d.clone())
    }
}

impl Remote for MemoryRemote {
    fn list(&self, prefix: &str) -> Result<Vec<RemoteEntry>> {
        Ok(self
            .objects
            .lock()
            .unwrap()
            .iter()
            .filter(|(k, _)| k.starts_with(prefix))
            .map(|(_, (_, e))| e.clone())
            .collect())
    }

    fn stat(&self, key: &str) -> Result<Option<RemoteEntry>> {
        Ok(self.objects.lock().unwrap().get(key).map(|(_, e)| e.clone()))
    }

    fn get(&self, key: &str) -> Result<Vec<u8>> {
        self.objects
            .lock()
            .unwrap()
            .get(key)
            .map(|(d, _)| d.clone())
            .ok_or_else(|| SyncError::Http { status: 404, what: key.to_string() })
    }

    fn put(&self, key: &str, data: &[u8], mtime: i64) -> Result<RemoteEntry> {
        let n = self.counter.fetch_add(1, Ordering::SeqCst);
        let e = RemoteEntry {
            key: key.to_string(),
            size: data.len() as u64,
            // Without ETags a server's time is the upload time, which always moves.
            mtime: if self.no_etags { mtime.max(0) + n as i64 + 1 } else { mtime },
            etag: if self.no_etags { None } else { Some(format!("\"v{n}\"")) },
        };
        self.objects.lock().unwrap().insert(key.to_string(), (data.to_vec(), e.clone()));
        Ok(e)
    }

    fn delete(&self, key: &str) -> Result<()> {
        self.objects.lock().unwrap().remove(key);
        Ok(())
    }
}
