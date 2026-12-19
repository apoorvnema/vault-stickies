//! The desktop's side: serves the notes folder to paired phones over HTTPS
//! on the local network, and announces itself with mDNS.
//!
//! Requests (all need `Authorization: Bearer <token>`):
//!
//! | request                         | answer                               |
//! |---------------------------------|--------------------------------------|
//! | `GET /v1/hello`                 | `{"name","id"}`                      |
//! | `GET /v1/list?prefix=P`         | `[{"key","size","mtime","etag"}]`    |
//! | `GET /v1/stat?key=K`            | one entry, or 404                    |
//! | `GET /v1/file?key=K`            | the bytes, or 404                    |
//! | `PUT /v1/file?key=K&mtime=T`    | the new entry                        |
//! | `DELETE /v1/file?key=K`         | `{}` (a note goes to `.trash`)       |
//! | `GET /v1/wait?since=S&ms=N`     | `{"token"}` once it differs from S, or after N ms |

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use sha2::{Digest, Sha256};

use super::client::{Hello, WireEntry};
use super::{hex, PairLink, SERVICE_TYPE};
use crate::error::{Result, SyncError};
use crate::remote::folder::FolderRemote;
use crate::remote::Remote;

const MAX_CONNECTIONS: usize = 16;
const MAX_BODY: usize = 32 << 20;
const MAX_HEAD: usize = 16 << 10;

// ---------------------------------------------------------------- identity

/// The desktop's self-signed certificate. Phones pin its fingerprint.
#[derive(Clone)]
pub struct Identity {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
}

impl Identity {
    pub fn generate() -> Result<Identity> {
        let mut params = rcgen::CertificateParams::new(vec!["vault-stickies.local".to_string()])
            .map_err(|e| SyncError::Other(format!("certificate: {e}")))?;
        params.distinguished_name.push(rcgen::DnType::CommonName, "Vault Stickies");
        params.not_before = rcgen::date_time_ymd(2024, 1, 1);
        params.not_after = rcgen::date_time_ymd(2124, 1, 1);
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(|e| SyncError::Other(format!("key: {e}")))?;
        let cert = params.self_signed(&key).map_err(|e| SyncError::Other(format!("certificate: {e}")))?;
        Ok(Identity { cert_der: cert.der().to_vec(), key_der: key.serialize_der() })
    }

    /// Reads `peer-cert.der` and `peer-key.der` from `dir`, making them the first time.
    pub fn load_or_create(dir: &Path) -> Result<Identity> {
        let (c, k) = (dir.join("peer-cert.der"), dir.join("peer-key.der"));
        if let (Ok(cert_der), Ok(key_der)) = (std::fs::read(&c), std::fs::read(&k)) {
            return Ok(Identity { cert_der, key_der });
        }
        let id = Identity::generate()?;
        std::fs::create_dir_all(dir)?;
        write_private(&k, &id.key_der)?;
        std::fs::write(&c, &id.cert_der)?;
        Ok(id)
    }

    /// SHA-256 of the certificate, hex: what phones pin.
    pub fn fingerprint(&self) -> String {
        hex(&Sha256::digest(&self.cert_der))
    }

    /// A short stable id (the mDNS instance name).
    pub fn id(&self) -> String {
        self.fingerprint()[..12].to_string()
    }
}

fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
        f.write_all(data)?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, data)?;
        Ok(())
    }
}

/// A short id for a notes folder (its path's hash).
pub fn folder_id(dir: &Path) -> String {
    hex(&Sha256::digest(dir.to_string_lossy().as_bytes()))[..16].to_string()
}

/// A new random token for a phone (32 bytes, base64url).
pub fn new_token() -> String {
    use base64::Engine;
    use rand::RngCore;
    let mut b = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut b);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

/// How a token is stored on the desktop: its SHA-256, hex.
pub fn token_hash(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

/// This machine's private IPv4 addresses, as `ip:port`, for the pairing link.
pub fn local_addrs(port: u16) -> Vec<String> {
    let mut v: Vec<(u8, String)> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| !i.is_loopback())
        .filter_map(|i| match i.ip() {
            std::net::IpAddr::V4(ip) if ip.is_private() || ip.is_link_local() => {
                // Home networks first, then the rest (VPNs, docker...).
                let rank = if ip.octets()[0] == 192 { 0 } else if ip.is_link_local() { 3 } else if ip.octets()[0] == 10 { 1 } else { 2 };
                Some((rank, format!("{ip}:{port}")))
            }
            _ => None,
        })
        .collect();
    v.sort();
    v.dedup();
    v.into_iter().map(|(_, a)| a).take(4).collect()
}

// ---------------------------------------------------------------- server

/// Says whether a request's token is allowed; also gets the phone's name.
pub type Gate = dyn Fn(&str, &str) -> bool + Send + Sync;

pub struct ServerOptions {
    /// The desktop's name, shown on the phone.
    pub name: String,
    /// The port to try first; another free one is used when it is taken.
    pub port: u16,
    /// Announce the server with mDNS.
    pub advertise: bool,
    /// Listen on all interfaces (false: localhost only, for tests).
    pub public: bool,
}

struct Ctx {
    remote: Arc<FolderRemote>,
    gate: Arc<Gate>,
    hello: Hello,
    stop: AtomicBool,
    conns: AtomicUsize,
}

pub struct PeerServer {
    port: u16,
    fingerprint: String,
    ctx: Arc<Ctx>,
    mdns: Option<mdns_sd::ServiceDaemon>,
}

impl PeerServer {
    pub fn start(identity: &Identity, remote: Arc<FolderRemote>, gate: Arc<Gate>, opts: ServerOptions) -> Result<PeerServer> {
        let host = if opts.public { Ipv4Addr::UNSPECIFIED } else { Ipv4Addr::LOCALHOST };
        let listener = TcpListener::bind(SocketAddr::from((host, opts.port))).or_else(|_| TcpListener::bind(SocketAddr::from((host, 0))))?;
        let port = listener.local_addr()?.port();

        let cert = CertificateDer::from(identity.cert_der.clone());
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key_der.clone()));
        let tls = ServerConfig::builder_with_provider(Arc::new(super::provider()))
            .with_safe_default_protocol_versions()
            .map_err(|e| SyncError::Other(e.to_string()))?
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .map_err(|e| SyncError::Other(format!("certificate: {e}")))?;
        let tls = Arc::new(tls);

        let remote_dir = remote.notes_dir().to_path_buf();
        let remote_dir = &remote_dir;
        let ctx = Arc::new(Ctx {
            remote,
            gate,
            hello: Hello { name: opts.name.clone(), id: identity.id(), folder: folder_id(remote_dir) },
            stop: AtomicBool::new(false),
            conns: AtomicUsize::new(0),
        });
        let c2 = ctx.clone();
        std::thread::Builder::new().name("peer-server".into()).spawn(move || {
            for stream in listener.incoming() {
                if c2.stop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                if c2.conns.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
                    continue; // dropped: the phone retries
                }
                c2.conns.fetch_add(1, Ordering::SeqCst);
                let (ctx, tls) = (c2.clone(), tls.clone());
                let _ = std::thread::Builder::new().name("peer-conn".into()).spawn(move || {
                    let _ = serve(stream, tls, &ctx);
                    ctx.conns.fetch_sub(1, Ordering::SeqCst);
                });
            }
        })?;

        let mdns = if opts.advertise { advertise(&identity.id(), &opts.name, &identity.fingerprint(), port).ok() } else { None };
        Ok(PeerServer { port, fingerprint: identity.fingerprint(), ctx, mdns })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// The link a new phone scans. `addrs` defaults to this machine's addresses.
    pub fn pair_link(&self, token: &str, addrs: Option<Vec<String>>) -> PairLink {
        PairLink {
            name: self.ctx.hello.name.clone(),
            id: self.ctx.hello.id.clone(),
            fingerprint: self.fingerprint.clone(),
            token: token.to_string(),
            addrs: addrs.unwrap_or_else(|| local_addrs(self.port)),
        }
    }

    pub fn stop(&self) {
        if self.ctx.stop.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Some(d) = &self.mdns {
            let _ = d.shutdown();
        }
        // Wakes the accept loop.
        let _ = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, self.port)), Duration::from_millis(300));
    }
}

impl Drop for PeerServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn advertise(id: &str, name: &str, fp: &str, port: u16) -> std::result::Result<mdns_sd::ServiceDaemon, mdns_sd::Error> {
    let daemon = mdns_sd::ServiceDaemon::new()?;
    let props = [("name", name), ("fp", fp)];
    let info = mdns_sd::ServiceInfo::new(SERVICE_TYPE, id, &format!("vs-{id}.local."), "", port, &props[..])?.enable_addr_auto();
    daemon.register(info)?;
    Ok(daemon)
}

// ---------------------------------------------------------------- HTTP

struct Request {
    method: String,
    path: String,
    query: Vec<(String, String)>,
    token: String,
    device: String,
    body: Vec<u8>,
    close: bool,
}

impl Request {
    fn q(&self, k: &str) -> Option<&str> {
        self.query.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str())
    }
}

struct Response {
    status: u16,
    ctype: &'static str,
    body: Vec<u8>,
}

fn json<T: serde::Serialize>(v: &T) -> Response {
    Response { status: 200, ctype: "application/json", body: serde_json::to_vec(v).unwrap_or_default() }
}

fn text(status: u16, msg: &str) -> Response {
    Response { status, ctype: "text/plain; charset=utf-8", body: msg.as_bytes().to_vec() }
}

fn decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned()
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn serve(tcp: TcpStream, tls: Arc<ServerConfig>, ctx: &Ctx) -> std::io::Result<()> {
    tcp.set_read_timeout(Some(Duration::from_secs(60)))?;
    tcp.set_nodelay(true)?;
    let conn = ServerConnection::new(tls).map_err(std::io::Error::other)?;
    let mut s = StreamOwned::new(conn, tcp);
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 16 << 10];
    loop {
        let head_end = loop {
            if let Some(i) = find(&buf, b"\r\n\r\n") {
                break i + 4;
            }
            if buf.len() > MAX_HEAD {
                return Ok(());
            }
            let n = s.read(&mut chunk)?;
            if n == 0 {
                return Ok(());
            }
            buf.extend_from_slice(&chunk[..n]);
        };
        let (mut req, len) = {
            let mut headers = [httparse::EMPTY_HEADER; 32];
            let mut r = httparse::Request::new(&mut headers);
            if !matches!(r.parse(&buf[..head_end]), Ok(httparse::Status::Complete(_))) {
                return Ok(());
            }
            let mut len = 0usize;
            let (mut token, mut device, mut close) = (String::new(), String::new(), r.version == Some(0));
            for h in r.headers.iter() {
                let v = String::from_utf8_lossy(h.value).trim().to_string();
                match h.name.to_ascii_lowercase().as_str() {
                    "content-length" => len = v.parse().unwrap_or(usize::MAX),
                    "authorization" => token = v.strip_prefix("Bearer ").unwrap_or("").to_string(),
                    "x-device-name" => device = decode(&v),
                    "connection" => close = v.eq_ignore_ascii_case("close"),
                    _ => {}
                }
            }
            let full = r.path.unwrap_or("/");
            let (path, qs) = full.split_once('?').unwrap_or((full, ""));
            let query = qs
                .split('&')
                .filter(|p| !p.is_empty())
                .map(|p| {
                    let (k, v) = p.split_once('=').unwrap_or((p, ""));
                    (decode(k), decode(v))
                })
                .collect();
            let req = Request { method: r.method.unwrap_or("").to_string(), path: path.to_string(), query, token, device, body: Vec::new(), close };
            (req, len)
        };
        if len > MAX_BODY {
            write_response(&mut s, &text(413, "too large"), true)?;
            return Ok(());
        }
        while buf.len() < head_end + len {
            let n = s.read(&mut chunk)?;
            if n == 0 {
                return Ok(());
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        req.body = buf[head_end..head_end + len].to_vec();
        buf.drain(..head_end + len);
        let res = handle(&req, ctx);
        write_response(&mut s, &res, req.close)?;
        if req.close || ctx.stop.load(Ordering::SeqCst) {
            return Ok(());
        }
    }
}

fn write_response(s: &mut impl Write, r: &Response, close: bool) -> std::io::Result<()> {
    let reason = match r.status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        413 => "Payload Too Large",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: {}\r\n\r\n",
        r.status,
        r.ctype,
        r.body.len(),
        if close { "close" } else { "keep-alive" }
    );
    s.write_all(head.as_bytes())?;
    s.write_all(&r.body)?;
    s.flush()
}

fn handle(req: &Request, ctx: &Ctx) -> Response {
    if req.token.is_empty() || !(ctx.gate)(&req.token, &req.device) {
        std::thread::sleep(Duration::from_millis(300));
        return text(401, "not paired");
    }
    let remote = &ctx.remote;
    let key = req.q("key").unwrap_or("");
    let fail = |e: SyncError| match e {
        SyncError::Other(m) if m.starts_with("bad key") => text(400, &m),
        SyncError::Http { status: 404, .. } => text(404, "not found"),
        e => text(500, &e.to_string()),
    };
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/v1/hello") => json(&ctx.hello),
        ("GET", "/v1/list") => match remote.list(req.q("prefix").unwrap_or("")) {
            Ok(v) => json(&v.into_iter().map(WireEntry::from).collect::<Vec<_>>()),
            Err(e) => fail(e),
        },
        ("GET", "/v1/stat") => match remote.stat(key) {
            Ok(Some(e)) => json(&WireEntry::from(e)),
            Ok(None) => text(404, "not found"),
            Err(e) => fail(e),
        },
        ("GET", "/v1/file") => match remote.get(key) {
            Ok(b) => Response { status: 200, ctype: "application/octet-stream", body: b },
            Err(e) => fail(e),
        },
        ("PUT", "/v1/file") => {
            let mtime = req.q("mtime").and_then(|m| m.parse().ok()).unwrap_or(0);
            match remote.put(key, &req.body, mtime) {
                Ok(e) => json(&WireEntry::from(e)),
                Err(e) => fail(e),
            }
        }
        ("DELETE", "/v1/file") => match remote.delete(key) {
            Ok(()) => json(&serde_json::json!({})),
            Err(e) => fail(e),
        },
        ("GET", "/v1/wait") => {
            let ms = req.q("ms").and_then(|m| m.parse::<u64>().ok()).unwrap_or(0).min(30_000);
            match remote.wait_change(req.q("since").unwrap_or(""), Duration::from_millis(ms)) {
                Ok(t) => json(&serde_json::json!({ "token": t })),
                Err(e) => fail(e),
            }
        }
        _ => text(404, "unknown request"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::peer::{PeerConfig, PeerRemote};
    use crate::remote::folder::PEER_PREFIX;
    use crate::{sync, FsStore, SyncConfig, SyncState};
    use std::fs;

    fn start(dir: &Path, token: &'static str) -> (PeerServer, Identity) {
        let id = Identity::load_or_create(&dir.join("conf")).unwrap();
        let remote = Arc::new(FolderRemote::new(dir.join("Sticky"), dir.join("side")));
        fs::create_dir_all(dir.join("Sticky")).unwrap();
        let gate: Arc<Gate> = Arc::new(move |t: &str, _d: &str| t == token);
        let opts = ServerOptions { name: "Desk".into(), port: 0, advertise: false, public: false };
        (PeerServer::start(&id, remote, gate, opts).unwrap(), id)
    }

    fn phone(link: &PairLink) -> PeerRemote {
        PeerRemote::new(PeerConfig { addrs: link.addrs.clone(), fingerprint: link.fingerprint.clone(), token: link.token.clone(), device: "Pixel".into() })
    }

    #[test]
    fn a_phone_syncs_over_https() {
        let tmp = tempfile::tempdir().unwrap();
        let (srv, id) = start(tmp.path(), "good");
        // The identity is kept.
        assert_eq!(Identity::load_or_create(&tmp.path().join("conf")).unwrap().fingerprint(), id.fingerprint());
        let link = srv.pair_link("good", Some(vec!["127.0.0.1:1".into(), format!("127.0.0.1:{}", srv.port())]));
        let link = PairLink::parse(&link.to_link()).unwrap();
        let peer = phone(&link);
        let hello = peer.hello().unwrap();
        assert_eq!((hello.name.as_str(), hello.id.as_str()), ("Desk", id.id().as_str()));
        // The dead address was skipped and the working one remembered.
        assert_eq!(peer.working_addr(), Some(format!("127.0.0.1:{}", srv.port())));

        let pdir = tmp.path().join("phone");
        fs::create_dir_all(&pdir).unwrap();
        fs::write(pdir.join("From phone.md"), "hi ünïcode").unwrap();
        fs::write(tmp.path().join("Sticky/From desk.md"), "hello").unwrap();
        let cfg = SyncConfig::new(PEER_PREFIX, "", "Pixel", "peer");
        let mut st = SyncState::default();
        let r = sync(&FsStore::new(&pdir), &peer, &cfg, &mut st).unwrap();
        assert_eq!((r.uploaded.len(), r.downloaded.len()), (1, 1));
        assert_eq!(fs::read_to_string(tmp.path().join("Sticky/From phone.md")).unwrap(), "hi ünïcode");
        assert_eq!(fs::read_to_string(pdir.join("From desk.md")).unwrap(), "hello");

        // Waiting: answers at once with a stale token, otherwise on the next change.
        let t = peer.wait("", Duration::ZERO).unwrap();
        assert_eq!(peer.wait("stale", Duration::from_secs(5)).unwrap(), t);
        let notes = tmp.path().join("Sticky");
        let h = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            fs::write(notes.join("New.md"), "new").unwrap();
        });
        let start = std::time::Instant::now();
        assert_ne!(peer.wait(&t, Duration::from_secs(10)).unwrap(), t);
        assert!(start.elapsed() < Duration::from_secs(3));
        h.join().unwrap();
        assert_eq!(sync(&FsStore::new(&pdir), &peer, &cfg, &mut st).unwrap().downloaded, vec!["New.md"]);

        // Bad keys are refused.
        assert!(peer.get("../conf/peer-key.der").is_err());
        srv.stop();
    }

    #[test]
    fn strangers_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let (srv, id) = start(tmp.path(), "good");
        let addr = vec![format!("127.0.0.1:{}", srv.port())];

        // Wrong token.
        let mut link = srv.pair_link("bad", Some(addr.clone()));
        match phone(&link).hello() {
            Err(SyncError::Http { status: 401, .. }) => {}
            other => panic!("{other:?}"),
        }
        // Right token, but another computer's certificate.
        link.token = "good".into();
        link.fingerprint = Identity::generate().unwrap().fingerprint();
        assert_ne!(link.fingerprint, id.fingerprint());
        match phone(&link).hello() {
            Err(SyncError::Network(m)) => assert!(m.contains("certificate changed") || m.contains("paired"), "{m}"),
            other => panic!("{other:?}"),
        }
        // A stopped server is unreachable (offline, not an error to show loudly).
        srv.stop();
        link.fingerprint = id.fingerprint();
        std::thread::sleep(Duration::from_millis(200));
        assert!(matches!(phone(&link).list("Sticky/"), Err(SyncError::Network(_))));
    }

    #[test]
    fn tokens_and_addresses() {
        let t = new_token();
        assert_eq!(t.len(), 43);
        assert_ne!(t, new_token());
        assert_eq!(token_hash("a"), "ca978112ca1bbdcafac231b39a23dc4da786eff8147c4e72b9807785afee48bb");
        for a in local_addrs(47321) {
            assert!(a.ends_with(":47321"), "{a}");
        }
    }
}

#[cfg(test)]
mod mdns_test {
    use super::*;

    /// Multicast isn't available everywhere (containers), hence ignored by default.
    #[test]
    #[ignore]
    fn announces_itself() {
        let tmp = tempfile::tempdir().unwrap();
        let id = Identity::generate().unwrap();
        let remote = Arc::new(FolderRemote::new(tmp.path().join("n"), tmp.path().join("s")));
        let gate: Arc<Gate> = Arc::new(|_: &str, _: &str| false);
        let srv = PeerServer::start(&id, remote, gate, ServerOptions { name: "Desk PC".into(), port: 0, advertise: true, public: true }).unwrap();
        let browser = mdns_sd::ServiceDaemon::new().unwrap();
        let rx = browser.browse(SERVICE_TYPE).unwrap();
        let end = std::time::Instant::now() + Duration::from_secs(8);
        while let Ok(ev) = rx.recv_timeout(end.saturating_duration_since(std::time::Instant::now())) {
            if let mdns_sd::ServiceEvent::ServiceResolved(info) = ev {
                if info.get_fullname().starts_with(&id.id()) {
                    assert_eq!(info.get_port(), srv.port());
                    assert_eq!(info.get_property_val_str("name"), Some("Desk PC"));
                    assert_eq!(info.get_property_val_str("fp"), Some(id.fingerprint().as_str()));
                    return;
                }
            }
        }
        panic!("not found");
    }
}
