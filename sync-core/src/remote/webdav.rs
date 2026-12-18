//! WebDAV, laid out as the Remotely Sync plugin does: everything lives under
//! `<server url>/<base dir>/`, where the base dir defaults to the vault name.

use std::collections::VecDeque;

use super::{agent, encode_path, http_err, Remote, RemoteEntry};
use crate::error::{Result, SyncError};
use base64::Engine;

#[derive(Debug, Clone)]
pub struct WebdavConfig {
    /// Server address, e.g. `https://cloud.example.com/remote.php/dav/files/me`.
    pub url: String,
    pub username: String,
    pub password: String,
    /// The plugin's `remoteBaseDir`, or the vault name when that is empty.
    pub base_dir: String,
}

pub struct WebdavRemote {
    cfg: WebdavConfig,
    agent: ureq::Agent,
    root: String,
    root_path: String,
}

const PROPFIND_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/><d:getcontentlength/><d:getlastmodified/><d:getetag/></d:prop></d:propfind>"#;

impl WebdavRemote {
    pub fn new(cfg: WebdavConfig) -> Self {
        let base = cfg.url.trim_end_matches('/').to_string();
        let dir = cfg.base_dir.trim_matches('/');
        let root = if dir.is_empty() { format!("{base}/") } else { format!("{base}/{}/", encode_path(dir)) };
        let root_path = decode(path_of(&root));
        WebdavRemote { cfg, agent: agent(), root, root_path }
    }

    fn url(&self, key: &str) -> String {
        format!("{}{}", self.root, encode_path(key))
    }

    fn req(&self, method: &str, url: &str) -> ureq::Request {
        let mut r = self.agent.request(method, url);
        if !self.cfg.username.is_empty() || !self.cfg.password.is_empty() {
            let tok = base64::engine::general_purpose::STANDARD
                .encode(format!("{}:{}", self.cfg.username, self.cfg.password));
            r = r.set("Authorization", &format!("Basic {tok}"));
        }
        r
    }

    fn propfind(&self, url: &str, depth: &str) -> Result<Option<Vec<RemoteEntry>>> {
        let res = self
            .req("PROPFIND", url)
            .set("Depth", depth)
            .set("Content-Type", "application/xml; charset=utf-8")
            .send_string(PROPFIND_BODY);
        let body = match res {
            Ok(r) => r.into_string().map_err(|e| SyncError::Network(e.to_string()))?,
            Err(ureq::Error::Status(404, _)) => return Ok(None),
            Err(e) => return Err(http_err(e, &format!("PROPFIND {url}"))),
        };
        self.parse_multistatus(&body).map(Some)
    }

    fn parse_multistatus(&self, body: &str) -> Result<Vec<RemoteEntry>> {
        let doc = roxmltree::Document::parse(body)
            .map_err(|e| SyncError::BadRemoteData(format!("WebDAV answer is not XML: {e}")))?;
        let mut out = Vec::new();
        for resp in doc.descendants().filter(|n| n.tag_name().name() == "response") {
            let Some(href) = child_text(resp, "href") else { continue };
            let path = decode(path_of(&href));
            let Some(rel) = path.strip_prefix(&self.root_path) else { continue };
            let mut entry = RemoteEntry { key: rel.to_string(), size: 0, mtime: 0, etag: None };
            let mut is_dir = path.ends_with('/');
            for ps in resp.children().filter(|n| n.tag_name().name() == "propstat") {
                let ok = child_text(ps, "status").map(|s| s.contains(" 200")).unwrap_or(true);
                let Some(prop) = ps.children().find(|n| n.tag_name().name() == "prop") else { continue };
                if !ok {
                    continue;
                }
                for p in prop.children().filter(|n| n.is_element()) {
                    let text = p.text().unwrap_or("").trim();
                    match p.tag_name().name() {
                        "resourcetype" => {
                            if p.children().any(|c| c.tag_name().name() == "collection") {
                                is_dir = true;
                            }
                        }
                        "getcontentlength" => entry.size = text.parse().unwrap_or(0),
                        "getlastmodified" => {
                            entry.mtime = chrono::DateTime::parse_from_rfc2822(text)
                                .map(|d| d.timestamp_millis())
                                .unwrap_or(0)
                        }
                        "getetag" if !text.is_empty() => entry.etag = Some(text.to_string()),
                        _ => {}
                    }
                }
            }
            if is_dir && !entry.key.is_empty() && !entry.key.ends_with('/') {
                entry.key.push('/');
            }
            out.push(entry);
        }
        Ok(out)
    }

    fn mkcol_parents(&self, key: &str) -> Result<()> {
        // The root itself, then each folder on the way to `key`.
        let mut urls = Vec::new();
        let base = self.cfg.url.trim_end_matches('/');
        let mut acc = base.to_string();
        for seg in self.cfg.base_dir.trim_matches('/').split('/').filter(|s| !s.is_empty()) {
            acc = format!("{acc}/{}", super::encode_segment(seg));
            urls.push(format!("{acc}/"));
        }
        let parts: Vec<&str> = key.split('/').collect();
        let mut prefix = String::new();
        for seg in &parts[..parts.len().saturating_sub(1)] {
            prefix.push_str(seg);
            prefix.push('/');
            urls.push(self.url(&prefix));
        }
        for u in urls {
            match self.req("MKCOL", &u).call() {
                Ok(_) | Err(ureq::Error::Status(405, _)) | Err(ureq::Error::Status(301, _)) => {}
                Err(e) => return Err(http_err(e, &format!("MKCOL {u}"))),
            }
        }
        Ok(())
    }
}

impl Remote for WebdavRemote {
    fn list(&self, prefix: &str) -> Result<Vec<RemoteEntry>> {
        let start = match prefix.rfind('/') {
            Some(i) => &prefix[..=i],
            None => "",
        };
        let mut out = Vec::new();
        let mut queue = VecDeque::from([start.to_string()]);
        while let Some(folder) = queue.pop_front() {
            let Some(items) = self.propfind(&self.url(&folder), "1")? else { continue };
            for e in items {
                if e.key == folder || e.key.is_empty() {
                    continue;
                }
                if e.is_folder() {
                    queue.push_back(e.key.clone());
                }
                if e.key.starts_with(prefix) {
                    out.push(e);
                }
            }
        }
        Ok(out)
    }

    fn stat(&self, key: &str) -> Result<Option<RemoteEntry>> {
        Ok(self.propfind(&self.url(key), "0")?.and_then(|v| v.into_iter().next()).map(|mut e| {
            if e.key.is_empty() {
                e.key = key.to_string();
            }
            e
        }))
    }

    fn get(&self, key: &str) -> Result<Vec<u8>> {
        let url = self.url(key);
        let res = self.req("GET", &url).call().map_err(|e| http_err(e, &format!("GET {key}")))?;
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut res.into_reader(), &mut buf)?;
        Ok(buf)
    }

    #[allow(clippy::result_large_err)] // ureq::Error, used only inside
    fn put(&self, key: &str, data: &[u8], _mtime: i64) -> Result<RemoteEntry> {
        let url = self.url(key);
        let send = || self.req("PUT", &url).set("Content-Type", "application/octet-stream").send_bytes(data);
        match send() {
            Ok(_) => {}
            Err(ureq::Error::Status(409 | 404, _)) => {
                self.mkcol_parents(key)?;
                send().map_err(|e| http_err(e, &format!("PUT {key}")))?;
            }
            Err(e) => return Err(http_err(e, &format!("PUT {key}"))),
        }
        self.stat(key)?
            .ok_or_else(|| SyncError::Other(format!("{key} is missing right after it was uploaded")))
    }

    fn delete(&self, key: &str) -> Result<()> {
        match self.req("DELETE", &self.url(key)).call() {
            Ok(_) | Err(ureq::Error::Status(404, _)) => Ok(()),
            Err(e) => Err(http_err(e, &format!("DELETE {key}"))),
        }
    }
}

fn child_text<'a>(n: roxmltree::Node<'a, 'a>, name: &str) -> Option<String> {
    n.children().find(|c| c.tag_name().name() == name).and_then(|c| c.text()).map(|s| s.trim().to_string())
}

/// The path part of an absolute URL, or the string itself if it is a path.
fn path_of(s: &str) -> &str {
    match s.find("://") {
        Some(i) => {
            let rest = &s[i + 3..];
            rest.find('/').map(|j| &rest[j..]).unwrap_or("/")
        }
        None => s,
    }
}

fn decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nextcloud_style_multistatus() {
        let r = WebdavRemote::new(WebdavConfig {
            url: "https://h/remote.php/dav/files/me".into(),
            username: String::new(),
            password: String::new(),
            base_dir: "My Vault".into(),
        });
        let xml = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:">
 <d:response><d:href>/remote.php/dav/files/me/My%20Vault/Sticky/</d:href>
  <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype><d:getlastmodified>Wed, 16 Dec 2026 10:00:00 GMT</d:getlastmodified></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
 <d:response><d:href>https://h/remote.php/dav/files/me/My%20Vault/Sticky/Shop%20list.md</d:href>
  <d:propstat><d:prop><d:resourcetype/><d:getcontentlength>12</d:getcontentlength><d:getlastmodified>Wed, 16 Dec 2026 10:00:01 GMT</d:getlastmodified><d:getetag>"abc"</d:getetag></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>
  <d:propstat><d:prop><d:quota/></d:prop><d:status>HTTP/1.1 404 Not Found</d:status></d:propstat></d:response>
</d:multistatus>"#;
        let v = r.parse_multistatus(xml).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].key, "Sticky/");
        assert_eq!(v[1].key, "Sticky/Shop list.md");
        assert_eq!(v[1].size, 12);
        assert_eq!(v[1].etag.as_deref(), Some("\"abc\""));
        assert_eq!(v[1].mtime, 1_797_415_201_000);
    }
}
