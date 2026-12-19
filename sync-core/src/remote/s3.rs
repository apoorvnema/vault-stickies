//! S3 and S3-compatible storage (AWS, Cloudflare R2, MinIO, Backblaze B2...),
//! laid out as the Remotely Sync plugin does: object keys are vault paths at
//! the bucket root, and uploads carry `x-amz-meta-modification_time` (ms).
//! Requests are signed with AWS Signature Version 4.

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

use super::{agent, encode_segment, http_err, Remote, RemoteEntry};
use crate::error::{Result, SyncError};

#[derive(Debug, Clone)]
pub struct S3Config {
    /// e.g. `https://s3.us-east-1.amazonaws.com` or `https://<id>.r2.cloudflarestorage.com`.
    pub endpoint: String,
    pub region: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub bucket: String,
    /// `https://endpoint/bucket/key` instead of `https://bucket.endpoint/key`.
    pub path_style: bool,
}

pub struct S3Remote {
    cfg: S3Config,
    agent: ureq::Agent,
    scheme: String,
    host: String,
    base_path: String,
}

type HmacSha256 = Hmac<Sha256>;
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

fn hmac(key: &[u8], data: &str) -> Vec<u8> {
    let mut m = HmacSha256::new_from_slice(key).expect("any key length");
    m.update(data.as_bytes());
    m.finalize().into_bytes().to_vec()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn sha256_hex(b: &[u8]) -> String {
    hex(&Sha256::digest(b))
}

impl S3Remote {
    pub fn new(cfg: S3Config) -> Self {
        let ep = cfg.endpoint.trim_end_matches('/');
        let ep = if ep.contains("://") { ep.to_string() } else { format!("https://{ep}") };
        let (scheme, rest) = ep.split_once("://").unwrap();
        let (host, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, ""),
        };
        let (host, base_path) = if cfg.path_style {
            (host.to_string(), format!("{path}/{}", encode_segment(&cfg.bucket)))
        } else {
            (format!("{}.{host}", cfg.bucket), path.to_string())
        };
        S3Remote { scheme: scheme.to_string(), host, base_path, agent: agent(), cfg }
    }

    fn object_path(&self, key: &str) -> String {
        let enc: Vec<String> = key.split('/').map(encode_segment).collect();
        format!("{}/{}", self.base_path, enc.join("/"))
    }

    /// Builds and signs a request. `query` pairs are raw (unencoded).
    fn signed(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, String)],
        extra_headers: &[(&str, String)],
        payload_hash: &str,
    ) -> ureq::Request {
        let (url, headers) = self.sign(method, path, query, extra_headers, payload_hash, chrono::Utc::now());
        let mut req = self.agent.request(method, &url);
        for (k, v) in &headers {
            if k != "host" {
                req = req.set(k, v);
            }
        }
        req
    }

    /// AWS Signature Version 4: returns the URL and the headers to send
    /// (`authorization` included).
    fn sign(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, String)],
        extra_headers: &[(&str, String)],
        payload_hash: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> (String, Vec<(String, String)>) {
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date = now.format("%Y%m%d").to_string();

        let mut q: Vec<(String, String)> =
            query.iter().map(|(k, v)| (encode_segment(k), encode_segment(v))).collect();
        q.sort();
        let canonical_query = q.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&");

        let mut headers: Vec<(String, String)> = vec![
            ("host".into(), self.host.clone()),
            ("x-amz-content-sha256".into(), payload_hash.to_string()),
            ("x-amz-date".into(), amz_date.clone()),
        ];
        for (k, v) in extra_headers {
            headers.push((k.to_lowercase(), v.trim().to_string()));
        }
        headers.sort();
        let canonical_headers: String = headers.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
        let signed_headers = headers.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(";");

        let canonical_path = if path.is_empty() { "/".to_string() } else { path.to_string() };
        let canonical_request = format!(
            "{method}\n{canonical_path}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
        );
        let scope = format!("{date}/{}/s3/aws4_request", self.cfg.region);
        let to_sign = format!("AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}", sha256_hex(canonical_request.as_bytes()));
        let k_date = hmac(format!("AWS4{}", self.cfg.secret_access_key).as_bytes(), &date);
        let k_region = hmac(&k_date, &self.cfg.region);
        let k_service = hmac(&k_region, "s3");
        let k_signing = hmac(&k_service, "aws4_request");
        let signature = hex(&hmac(&k_signing, &to_sign));
        headers.push((
            "authorization".into(),
            format!(
                "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
                self.cfg.access_key_id
            ),
        ));

        let mut url = format!("{}://{}{}", self.scheme, self.host, canonical_path);
        if !canonical_query.is_empty() {
            url.push('?');
            url.push_str(&canonical_query);
        }
        (url, headers)
    }

    fn head(&self, key: &str) -> Result<Option<RemoteEntry>> {
        let res = self.signed("HEAD", &self.object_path(key), &[], &[], EMPTY_SHA256).call();
        let r = match res {
            Ok(r) => r,
            Err(ureq::Error::Status(404, _)) => return Ok(None),
            Err(e) => return Err(http_err(e, &format!("HEAD {key}"))),
        };
        let mut mtime = r
            .header("last-modified")
            .and_then(|s| chrono::DateTime::parse_from_rfc2822(s).ok())
            .map(|d| d.timestamp_millis())
            .unwrap_or(0);
        if let Some(m) = r.header("x-amz-meta-modification_time").and_then(|s| s.trim().parse::<i64>().ok()) {
            mtime = m;
        }
        Ok(Some(RemoteEntry {
            key: key.to_string(),
            size: r.header("content-length").and_then(|s| s.parse().ok()).unwrap_or(0),
            mtime,
            etag: r.header("etag").map(str::to_string),
        }))
    }
}

impl Remote for S3Remote {
    fn list(&self, prefix: &str) -> Result<Vec<RemoteEntry>> {
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        let path = if self.base_path.is_empty() { "/".to_string() } else { format!("{}/", self.base_path) };
        loop {
            let mut q = vec![("list-type", "2".to_string())];
            if !prefix.is_empty() {
                q.push(("prefix", prefix.to_string()));
            }
            if let Some(t) = &token {
                q.push(("continuation-token", t.clone()));
            }
            let body = self
                .signed("GET", &path, &q, &[], EMPTY_SHA256)
                .call()
                .map_err(|e| http_err(e, "list bucket"))?
                .into_string()
                .map_err(|e| SyncError::Network(e.to_string()))?;
            let doc = roxmltree::Document::parse(&body)
                .map_err(|e| SyncError::BadRemoteData(format!("S3 list is not XML: {e}")))?;
            for c in doc.descendants().filter(|n| n.tag_name().name() == "Contents") {
                let text = |name: &str| {
                    c.children().find(|n| n.tag_name().name() == name).and_then(|n| n.text()).unwrap_or("").to_string()
                };
                out.push(RemoteEntry {
                    key: text("Key"),
                    size: text("Size").parse().unwrap_or(0),
                    mtime: chrono::DateTime::parse_from_rfc3339(&text("LastModified"))
                        .map(|d| d.timestamp_millis())
                        .unwrap_or(0),
                    etag: Some(text("ETag")).filter(|s| !s.is_empty()),
                });
            }
            let truncated = doc
                .descendants()
                .find(|n| n.tag_name().name() == "IsTruncated")
                .and_then(|n| n.text())
                .map(|t| t == "true")
                .unwrap_or(false);
            token = doc
                .descendants()
                .find(|n| n.tag_name().name() == "NextContinuationToken")
                .and_then(|n| n.text())
                .map(str::to_string);
            if !truncated || token.is_none() {
                break;
            }
        }
        Ok(out)
    }

    fn stat(&self, key: &str) -> Result<Option<RemoteEntry>> {
        self.head(key)
    }

    fn get(&self, key: &str) -> Result<Vec<u8>> {
        let res = self
            .signed("GET", &self.object_path(key), &[], &[], EMPTY_SHA256)
            .call()
            .map_err(|e| http_err(e, &format!("GET {key}")))?;
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut res.into_reader(), &mut buf)?;
        Ok(buf)
    }

    fn put(&self, key: &str, data: &[u8], mtime: i64) -> Result<RemoteEntry> {
        let headers = [
            ("content-type", "application/octet-stream".to_string()),
            ("x-amz-meta-modification_time", mtime.to_string()),
            // What Remotely Save writes and reads (seconds).
            ("x-amz-meta-mtime", format!("{}", mtime as f64 / 1000.0)),
        ];
        self.signed("PUT", &self.object_path(key), &[], &headers, &sha256_hex(data))
            .send_bytes(data)
            .map_err(|e| http_err(e, &format!("PUT {key}")))?;
        self.head(key)?
            .ok_or_else(|| SyncError::Other(format!("{key} is missing right after it was uploaded")))
    }

    fn delete(&self, key: &str) -> Result<()> {
        match self.signed("DELETE", &self.object_path(key), &[], &[], EMPTY_SHA256).call() {
            Ok(_) | Err(ureq::Error::Status(404, _)) => Ok(()),
            Err(e) => Err(http_err(e, &format!("DELETE {key}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aws_example() -> S3Remote {
        S3Remote::new(S3Config {
            endpoint: "https://s3.amazonaws.com".into(),
            region: "us-east-1".into(),
            access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            bucket: "examplebucket".into(),
            path_style: false,
        })
    }

    fn signature(headers: &[(String, String)]) -> String {
        let auth = &headers.iter().find(|(k, _)| k == "authorization").unwrap().1;
        auth.rsplit("Signature=").next().unwrap().to_string()
    }

    fn example_time() -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339("2013-05-24T00:00:00Z").unwrap().with_timezone(&chrono::Utc)
    }

    /// The worked examples in AWS's "Signature Calculations for the
    /// Authorization Header" (sig-v4-header-based-auth) documentation.
    #[test]
    fn aws_documented_get_object_example() {
        let r = aws_example();
        let (url, h) = r.sign("GET", "/test.txt", &[], &[("Range", "bytes=0-9".into())], EMPTY_SHA256, example_time());
        assert_eq!(url, "https://examplebucket.s3.amazonaws.com/test.txt");
        assert_eq!(signature(&h), "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41");
    }

    #[test]
    fn aws_documented_list_objects_example() {
        let r = aws_example();
        let q = [("max-keys", "2".to_string()), ("prefix", "J".to_string())];
        let (url, h) = r.sign("GET", "/", &q, &[], EMPTY_SHA256, example_time());
        assert_eq!(url, "https://examplebucket.s3.amazonaws.com/?max-keys=2&prefix=J");
        assert_eq!(signature(&h), "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7");
    }

    #[test]
    fn aws_documented_put_object_example() {
        let r = aws_example();
        let body = b"Welcome to Amazon S3.";
        let headers = [
            ("Date", "Fri, 24 May 2013 00:00:00 GMT".to_string()),
            ("x-amz-storage-class", "REDUCED_REDUNDANCY".to_string()),
        ];
        let (_, h) = r.sign("PUT", "/test%24file.text", &[], &headers, &sha256_hex(body), example_time());
        assert_eq!(signature(&h), "98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd");
    }

    #[test]
    fn hosts_and_paths() {
        let mut cfg = S3Config {
            endpoint: "https://s3.eu-west-1.amazonaws.com".into(),
            region: "eu-west-1".into(),
            access_key_id: "AK".into(),
            secret_access_key: "SK".into(),
            bucket: "notes".into(),
            path_style: false,
        };
        let r = S3Remote::new(cfg.clone());
        assert_eq!(r.host, "notes.s3.eu-west-1.amazonaws.com");
        assert_eq!(r.object_path("Sticky/A b.md"), "/Sticky/A%20b.md");
        cfg.path_style = true;
        let r = S3Remote::new(cfg);
        assert_eq!(r.host, "s3.eu-west-1.amazonaws.com");
        assert_eq!(r.object_path("Sticky/A b.md"), "/notes/Sticky/A%20b.md");
    }
}
