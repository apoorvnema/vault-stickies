//! The phone's side: a [`Remote`] that talks to a desktop's peer server.

use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};

use super::hex;
use crate::error::{Result, SyncError};
use crate::remote::{Remote, RemoteEntry};

#[derive(Debug, Clone, Default)]
pub struct PeerConfig {
    /// `host:port` addresses to try, the last one that worked first.
    pub addrs: Vec<String>,
    /// SHA-256 of the desktop's certificate, hex.
    pub fingerprint: String,
    pub token: String,
    /// This device's name, shown in the desktop's list of phones.
    pub device: String,
}

/// Accepts exactly one certificate: the desktop's, by fingerprint. The
/// handshake signature is still checked against that certificate's key.
#[derive(Debug)]
struct Pinned {
    fingerprint: String,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        if hex(&Sha256::digest(end_entity.as_ref())) == self.fingerprint {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General("not the paired computer (certificate changed)".into()))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

pub struct PeerRemote {
    cfg: PeerConfig,
    agent: ureq::Agent,
    /// The address that answered last.
    current: Mutex<Option<String>>,
}

fn q(s: &str) -> String {
    crate::remote::encode_segment(s)
}

#[derive(serde::Deserialize, serde::Serialize)]
pub(crate) struct WireEntry {
    pub key: String,
    pub size: u64,
    pub mtime: i64,
    pub etag: Option<String>,
}

impl From<WireEntry> for RemoteEntry {
    fn from(w: WireEntry) -> Self {
        RemoteEntry { key: w.key, size: w.size, mtime: w.mtime, etag: w.etag }
    }
}

impl From<RemoteEntry> for WireEntry {
    fn from(e: RemoteEntry) -> Self {
        WireEntry { key: e.key, size: e.size, mtime: e.mtime, etag: e.etag }
    }
}

/// What the desktop says about itself.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct Hello {
    pub name: String,
    pub id: String,
    /// Names the desktop's notes folder: when it changes, the phone starts
    /// over (merging both sides) instead of reading the new folder's missing
    /// notes as deletions.
    #[serde(default)]
    pub folder: String,
}

impl PeerRemote {
    pub fn new(cfg: PeerConfig) -> PeerRemote {
        let provider = Arc::new(super::provider());
        let verifier = Arc::new(Pinned { fingerprint: cfg.fingerprint.to_ascii_lowercase(), provider: provider.clone() });
        let tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("TLS versions")
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        let agent = ureq::AgentBuilder::new()
            .tls_config(Arc::new(tls))
            .timeout_connect(Duration::from_secs(3))
            .timeout_read(Duration::from_secs(45))
            .timeout_write(Duration::from_secs(30))
            .build();
        PeerRemote { cfg, agent, current: Mutex::new(None) }
    }

    /// The address that answered last, to remember for next time.
    pub fn working_addr(&self) -> Option<String> {
        self.current.lock().unwrap().clone()
    }

    fn order(&self) -> Vec<String> {
        let mut v = Vec::new();
        if let Some(c) = self.current.lock().unwrap().clone() {
            v.push(c);
        }
        for a in &self.cfg.addrs {
            if !v.contains(a) {
                v.push(a.clone());
            }
        }
        v
    }

    /// Sends a request to the first address that answers. `what` names it in errors.
    fn call(&self, method: &str, path_query: &str, body: Option<&[u8]>, what: &str) -> Result<Option<ureq::Response>> {
        let mut last = None;
        for addr in self.order() {
            let req = self
                .agent
                .request(method, &format!("https://{addr}/v1/{path_query}"))
                .set("Authorization", &format!("Bearer {}", self.cfg.token))
                .set("X-Device-Name", &q(&self.cfg.device));
            let res = match body {
                Some(b) => req.send_bytes(b),
                None => req.call(),
            };
            match res {
                Ok(r) => {
                    *self.current.lock().unwrap() = Some(addr);
                    return Ok(Some(r));
                }
                Err(ureq::Error::Status(404, _)) => {
                    *self.current.lock().unwrap() = Some(addr);
                    return Ok(None);
                }
                Err(ureq::Error::Status(401, _)) => {
                    return Err(SyncError::Http { status: 401, what: "this phone is no longer paired with the computer".into() })
                }
                Err(ureq::Error::Status(status, r)) => {
                    let msg = r.into_string().unwrap_or_default();
                    return Err(SyncError::Http { status, what: format!("{what}: {msg}") });
                }
                Err(e) => last = Some(e),
            }
        }
        Err(SyncError::Network(match last {
            Some(e) => format!("the computer isn't reachable ({e})"),
            None => "no address for the computer".into(),
        }))
    }

    fn json<T: serde::de::DeserializeOwned>(r: ureq::Response) -> Result<T> {
        serde_json::from_reader(r.into_reader().take(16 << 20)).map_err(|e| SyncError::BadRemoteData(e.to_string()))
    }

    /// Says hello: checks the pairing and tells the desktop this phone's name.
    pub fn hello(&self) -> Result<Hello> {
        let r = self.call("GET", "hello", None, "hello")?.ok_or_else(|| SyncError::BadRemoteData("hello".into()))?;
        Self::json(r)
    }

    /// The desktop's change token, after up to `timeout` waiting for it to
    /// differ from `since` (empty: answer at once).
    pub fn wait(&self, since: &str, timeout: Duration) -> Result<String> {
        let path = format!("wait?since={}&ms={}", q(since), timeout.as_millis().min(30_000));
        let r = self.call("GET", &path, None, "wait")?.ok_or_else(|| SyncError::BadRemoteData("wait".into()))?;
        #[derive(serde::Deserialize)]
        struct T {
            token: String,
        }
        Ok(Self::json::<T>(r)?.token)
    }
}

impl Remote for PeerRemote {
    fn list(&self, prefix: &str) -> Result<Vec<RemoteEntry>> {
        let r = self.call("GET", &format!("list?prefix={}", q(prefix)), None, "list")?;
        match r {
            Some(r) => Ok(Self::json::<Vec<WireEntry>>(r)?.into_iter().map(Into::into).collect()),
            None => Ok(Vec::new()),
        }
    }

    fn stat(&self, key: &str) -> Result<Option<RemoteEntry>> {
        match self.call("GET", &format!("stat?key={}", q(key)), None, key)? {
            Some(r) => Ok(Some(Self::json::<WireEntry>(r)?.into())),
            None => Ok(None),
        }
    }

    fn get(&self, key: &str) -> Result<Vec<u8>> {
        let r = self.call("GET", &format!("file?key={}", q(key)), None, key)?.ok_or_else(|| SyncError::Http { status: 404, what: key.into() })?;
        let mut out = Vec::new();
        r.into_reader().take(64 << 20).read_to_end(&mut out)?;
        Ok(out)
    }

    fn put(&self, key: &str, data: &[u8], mtime: i64) -> Result<RemoteEntry> {
        let r = self
            .call("PUT", &format!("file?key={}&mtime={mtime}", q(key)), Some(data), key)?
            .ok_or_else(|| SyncError::Http { status: 404, what: key.into() })?;
        Ok(Self::json::<WireEntry>(r)?.into())
    }

    fn delete(&self, key: &str) -> Result<()> {
        self.call("DELETE", &format!("file?key={}", q(key)), None, key)?;
        Ok(())
    }
}
