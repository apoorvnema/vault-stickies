//! Tests against real servers. They are skipped unless the servers are given:
//!
//! ```sh
//! # WebDAV, e.g. WsgiDAV, Nextcloud or rclone serve webdav
//! VS_WEBDAV_URL=http://127.0.0.1:8089/dav VS_WEBDAV_USER=tester VS_WEBDAV_PASS=secret \
//! # S3, e.g. moto_server, MinIO or a real bucket you don't mind writing to
//! VS_S3_ENDPOINT=http://127.0.0.1:5055 VS_S3_BUCKET=vs-test VS_S3_REGION=us-east-1 \
//! VS_S3_KEY=test VS_S3_SECRET=test VS_S3_CREATE_BUCKET=1 \
//! cargo test --test live -- --test-threads=1
//! ```
//!
//! Each run writes under a fresh random folder, so it never touches other data.

use std::fs;
use std::time::{Duration, SystemTime};

use rand::RngCore;
use tempfile::TempDir;
use vault_stickies_sync::remote::s3::{S3Config, S3Remote};
use vault_stickies_sync::remote::webdav::{WebdavConfig, WebdavRemote};
use vault_stickies_sync::{remote_changed, sync, FsStore, Remote, SyncConfig, SyncError, SyncReport, SyncState};

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

fn run_id() -> String {
    let mut b = [0u8; 4];
    rand::thread_rng().fill_bytes(&mut b);
    format!("run-{}", b.iter().map(|x| format!("{x:02x}")).collect::<String>())
}

fn webdav(base_dir: &str) -> Option<WebdavRemote> {
    Some(WebdavRemote::new(WebdavConfig {
        url: env("VS_WEBDAV_URL")?,
        username: env("VS_WEBDAV_USER").unwrap_or_default(),
        password: env("VS_WEBDAV_PASS").unwrap_or_default(),
        base_dir: base_dir.to_string(),
    }))
}

fn s3() -> Option<S3Remote> {
    let cfg = S3Config {
        endpoint: env("VS_S3_ENDPOINT")?,
        region: env("VS_S3_REGION").unwrap_or_else(|| "us-east-1".into()),
        access_key_id: env("VS_S3_KEY").unwrap_or_default(),
        secret_access_key: env("VS_S3_SECRET").unwrap_or_default(),
        bucket: env("VS_S3_BUCKET")?,
        path_style: env("VS_S3_VIRTUAL_HOST").is_none(),
    };
    if env("VS_S3_CREATE_BUCKET").is_some() {
        // Test servers only (moto accepts unsigned requests).
        let url = format!("{}/{}", cfg.endpoint.trim_end_matches('/'), cfg.bucket);
        let _ = ureq::put(&url).call();
    }
    Some(S3Remote::new(cfg))
}

/// The rules every backend must follow (see the `Remote` trait).
fn conformance(r: &dyn Remote, root: &str) {
    let a = format!("{root}/Sticky/Shopping list ü 🗒️.md");
    let b = format!("{root}/Sticky/Sub folder/Deep.md");
    let e1 = r.put(&a, b"one", 1_766_000_000_123).unwrap();
    assert_eq!(e1.key, a);
    assert_eq!(e1.size, 3);
    r.put(&b, b"deep", 1_766_000_000_000).unwrap();

    let mut keys: Vec<String> =
        r.list(&format!("{root}/Sticky/")).unwrap().into_iter().filter(|e| !e.is_folder()).map(|e| e.key).collect();
    keys.sort();
    let mut want = vec![a.clone(), b.clone()];
    want.sort();
    assert_eq!(keys, want);

    assert_eq!(r.get(&a).unwrap(), b"one");
    let s = r.stat(&a).unwrap().unwrap();
    assert_eq!(s.size, 3);
    assert_eq!(s.fingerprint(), e1.fingerprint());

    std::thread::sleep(Duration::from_millis(1100)); // servers without ETags have 1 s times
    let e2 = r.put(&a, b"two!", 1_766_000_000_456).unwrap();
    assert_ne!(e2.fingerprint(), e1.fingerprint(), "a rewrite must change the fingerprint");
    assert_eq!(r.get(&a).unwrap(), b"two!");

    assert!(r.stat(&format!("{root}/Sticky/missing.md")).unwrap().is_none());
    assert!(r.list(&format!("{root}/nowhere/")).unwrap().is_empty());
    r.delete(&a).unwrap();
    r.delete(&a).unwrap(); // deleting a missing object is fine
    assert!(r.stat(&a).unwrap().is_none());
    r.delete(&b).unwrap();
}

struct Device {
    _tmp: TempDir,
    store: FsStore,
    state: SyncState,
    cfg: SyncConfig,
}

impl Device {
    fn new(name: &str, folder: &str, pw: &str) -> Self {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("notes");
        fs::create_dir_all(&dir).unwrap();
        Device { store: FsStore::new(dir), _tmp: tmp, state: SyncState::default(), cfg: SyncConfig::new(folder, pw, name, "live") }
    }
    fn sync(&mut self, r: &dyn Remote) -> SyncReport {
        sync(&self.store, r, &self.cfg, &mut self.state).unwrap()
    }
    fn write(&self, n: &str, t: &str) {
        let p = self.store.dir.join(n);
        fs::write(&p, t).unwrap();
        // A clearly newer file time, whatever the file system's resolution.
        let t = SystemTime::now() + Duration::from_secs(2);
        fs::File::options().write(true).open(&p).unwrap().set_modified(t).unwrap();
    }
    fn read(&self, n: &str) -> Option<String> {
        fs::read_to_string(self.store.dir.join(n)).ok()
    }
}

fn two_devices(r: &dyn Remote, folder: &str, pw: &str) {
    let mut a = Device::new("Laptop", folder, pw);
    let mut b = Device::new("Phone", folder, pw);
    a.write("Groceries.md", "---\ncolor: yellow\nupdated: 1\n---\n- [ ] milk\n- [ ] eggs\n");
    a.write("नमस्ते 🗒️.md", "hello\n");
    assert_eq!(a.sync(r).uploaded.len(), 2);
    assert_eq!(b.sync(r).downloaded.len(), 2);
    assert!(!remote_changed(r, &a.cfg, &a.state).unwrap());

    std::thread::sleep(Duration::from_millis(1100));
    a.write("Groceries.md", "---\ncolor: yellow\nupdated: 2\n---\n- [x] milk\n- [ ] eggs\n");
    b.write("Groceries.md", "---\ncolor: pink\nupdated: 3\n---\n- [ ] milk\n- [ ] eggs\n- [ ] tea\n");
    a.sync(r);
    assert!(remote_changed(r, &b.cfg, &b.state).unwrap());
    assert_eq!(b.sync(r).merged, vec!["Groceries.md"]);
    std::thread::sleep(Duration::from_millis(1100));
    a.sync(r);
    let want = "---\ncolor: pink\nupdated: 3\n---\n- [x] milk\n- [ ] eggs\n- [ ] tea\n";
    assert_eq!(a.read("Groceries.md").as_deref(), Some(want));
    assert_eq!(b.read("Groceries.md").as_deref(), Some(want));

    fs::remove_file(b.store.dir.join("नमस्ते 🗒️.md")).unwrap();
    assert_eq!(b.sync(r).deleted_remote, vec!["नमस्ते 🗒️.md"]);
    assert_eq!(a.sync(r).trashed_local, vec!["नमस्ते 🗒️.md"]);
    assert_eq!(a.sync(r), SyncReport::default());
    assert_eq!(b.sync(r), SyncReport::default());
}

#[test]
fn webdav_conformance() {
    let Some(r) = webdav("VS Test Vault") else { return eprintln!("skipped: set VS_WEBDAV_URL") };
    conformance(&r, &run_id());
}

#[test]
fn webdav_sync_plain_and_encrypted() {
    let id = run_id();
    let Some(r) = webdav(&format!("VS Test {id}")) else { return eprintln!("skipped: set VS_WEBDAV_URL") };
    two_devices(&r, "Sticky", "");
    let Some(r) = webdav(&format!("VS Test {id} enc")) else { return };
    two_devices(&r, "Sticky", "pässword");
}

#[test]
fn webdav_wrong_login_is_reported() {
    let Some(url) = env("VS_WEBDAV_USER").and(env("VS_WEBDAV_URL")) else { return eprintln!("skipped") };
    let r = WebdavRemote::new(WebdavConfig { url, username: "nobody".into(), password: "x".into(), base_dir: "V".into() });
    let mut d = Device::new("X", "Sticky", "");
    let err = sync(&d.store, &r, &d.cfg, &mut d.state).unwrap_err();
    assert!(matches!(err, SyncError::Http { status: 401, .. }), "{err}");
}

#[test]
fn s3_conformance() {
    let Some(r) = s3() else { return eprintln!("skipped: set VS_S3_ENDPOINT and VS_S3_BUCKET") };
    let root = run_id();
    conformance(&r, &root);
    // The plugin reads the file time from x-amz-meta-modification_time.
    let k = format!("{root}/t.md");
    r.put(&k, b"x", 1_766_123_456_789).unwrap();
    assert_eq!(r.stat(&k).unwrap().unwrap().mtime, 1_766_123_456_789);
    r.delete(&k).unwrap();
}

#[test]
fn s3_sync_plain_and_encrypted() {
    let Some(r) = s3() else { return eprintln!("skipped: set VS_S3_ENDPOINT and VS_S3_BUCKET") };
    // A unique notes folder per run keeps runs apart in one bucket.
    let id = run_id();
    two_devices(&r, &format!("{id}/Sticky"), "");
}

#[test]
fn s3_encrypted_sync() {
    // Encrypted names hide folders, so this needs a bucket of its own.
    let Some(r) = s3() else { return eprintln!("skipped") };
    if env("VS_S3_CREATE_BUCKET").is_none() {
        return eprintln!("skipped: needs VS_S3_CREATE_BUCKET to get an empty bucket");
    }
    let cfg = S3Config {
        endpoint: env("VS_S3_ENDPOINT").unwrap(),
        region: env("VS_S3_REGION").unwrap_or_else(|| "us-east-1".into()),
        access_key_id: env("VS_S3_KEY").unwrap_or_default(),
        secret_access_key: env("VS_S3_SECRET").unwrap_or_default(),
        bucket: format!("vs-enc-{}", run_id()),
        path_style: true,
    };
    let _ = ureq::put(&format!("{}/{}", cfg.endpoint.trim_end_matches('/'), cfg.bucket)).call();
    drop(r);
    two_devices(&S3Remote::new(cfg), "Sticky", "pässword");
}
