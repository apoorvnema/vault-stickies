//! A phone that syncs with the computer when it's on the same Wi-Fi and with
//! S3 when it's away, while the computer syncs with S3 too. Each route keeps
//! its own state file. The copies must agree, with no conflict copies and no
//! notes coming back from the dead.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, SystemTime};

use tempfile::TempDir;
use vault_stickies_sync::remote::folder::{FolderRemote, PEER_PREFIX};
use vault_stickies_sync::remote::memory::MemoryRemote;
use vault_stickies_sync::{sync_with_sibling, FsStore, Remote, SyncConfig, SyncReport, SyncState};

static CLOCK: AtomicI64 = AtomicI64::new(0);

fn write(dir: &Path, name: &str, text: &str) {
    let p = dir.join(name);
    fs::write(&p, text).unwrap();
    let t = SystemTime::now() - Duration::from_secs(3600) + Duration::from_millis(CLOCK.fetch_add(1000, Ordering::SeqCst) as u64);
    fs::File::options().write(true).open(&p).unwrap().set_modified(t).unwrap();
}

fn read(dir: &Path, name: &str) -> Option<String> {
    fs::read_to_string(dir.join(name)).ok()
}

fn notes(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".md"))
        .collect();
    v.sort();
    v
}

struct World {
    _tmp: TempDir,
    phone: PathBuf,
    desk: PathBuf,
    s3: MemoryRemote,
    peer: FolderRemote,
    side: PathBuf,
    phone_s3: SyncState,
    phone_peer: SyncState,
    desk_s3: SyncState,
    phone_s3_cfg: SyncConfig,
    phone_peer_cfg: SyncConfig,
    desk_cfg: SyncConfig,
}

fn ok(r: &SyncReport) -> &SyncReport {
    assert!(r.conflicts.is_empty(), "no conflict copies: {r:?}");
    r
}

impl World {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let phone = tmp.path().join("phone/Sticky");
        let desk = tmp.path().join("desk/Vault/Sticky");
        fs::create_dir_all(&phone).unwrap();
        fs::create_dir_all(&desk).unwrap();
        let side = tmp.path().join("desk-side");
        let peer = FolderRemote::new(&desk, &side);
        World {
            phone,
            desk,
            s3: MemoryRemote::new(),
            peer,
            side,
            _tmp: tmp,
            phone_s3: SyncState::default(),
            phone_peer: SyncState::default(),
            desk_s3: SyncState::default(),
            phone_s3_cfg: SyncConfig::new("Sticky", "pw", "Phone", "s3"),
            phone_peer_cfg: SyncConfig::new(PEER_PREFIX, "", "Phone", "peer"),
            desk_cfg: SyncConfig::new("Sticky", "pw", "Desk", "s3|desk"),
        }
    }
    fn phone_away(&mut self) -> SyncReport {
        let r = sync_with_sibling(&FsStore::new(&self.phone), &self.s3 as &dyn Remote, &self.phone_s3_cfg, &mut self.phone_s3, Some(&self.phone_peer)).unwrap();
        ok(&r);
        r
    }
    fn phone_home(&mut self) -> SyncReport {
        let r = sync_with_sibling(&FsStore::new(&self.phone), &self.peer as &dyn Remote, &self.phone_peer_cfg, &mut self.phone_peer, Some(&self.phone_s3)).unwrap();
        ok(&r);
        r
    }
    fn desk(&mut self) -> SyncReport {
        let h = FolderRemote::load_history(&self.side);
        let r = sync_with_sibling(&FsStore::new(&self.desk), &self.s3 as &dyn Remote, &self.desk_cfg, &mut self.desk_s3, Some(&h)).unwrap();
        ok(&r);
        r
    }
    fn agree(&self) {
        assert_eq!(notes(&self.phone), notes(&self.desk));
        for n in notes(&self.phone) {
            assert_eq!(read(&self.phone, &n), read(&self.desk, &n), "{n}");
        }
    }
}

#[test]
fn switching_routes_converges() {
    let mut w = World::new();
    write(&w.desk, "A.md", "one\ntwo\nthree\n");
    w.desk();
    w.phone_home();
    assert_eq!(read(&w.phone, "A.md").as_deref(), Some("one\ntwo\nthree\n"));

    // Away: edit and add, through S3; the computer picks it up from S3.
    write(&w.phone, "A.md", "one (phone)\ntwo\nthree\n");
    write(&w.phone, "B.md", "bee\n");
    w.phone_away();
    w.desk();
    w.agree();
    // Back home: the computer already has it all, nothing to do.
    let r = w.phone_home();
    assert!(r.downloaded.is_empty() && r.trashed_local.is_empty(), "{r:?}");
    w.agree();

    // Delete at home; the computer passes the deletion on to S3.
    fs::remove_file(w.phone.join("B.md")).unwrap();
    w.phone_home();
    assert!(read(&w.desk, "B.md").is_none());
    w.desk();
    // Away again: B stays gone, nothing changes.
    let r = w.phone_away();
    assert!(r.downloaded.is_empty() && r.uploaded.is_empty(), "{r:?}");
    assert!(read(&w.phone, "B.md").is_none());

    // Delete while away, before the computer saw anything: home sync trashes it there.
    write(&w.desk, "C.md", "sea\n");
    w.desk();
    w.phone_away();
    fs::remove_file(w.phone.join("C.md")).unwrap();
    w.phone_away();
    w.phone_home();
    assert!(read(&w.desk, "C.md").is_none());
    w.desk();
    w.agree();

    // Both edit different lines: phone away, computer at the same time.
    write(&w.desk, "M.md", "1\n2\n3\n4\n5\n");
    w.desk();
    w.phone_away();
    w.phone_home();
    write(&w.phone, "M.md", "1 phone\n2\n3\n4\n5\n");
    w.phone_away();
    write(&w.desk, "M.md", "1\n2\n3\n4\n5 desk\n");
    w.desk(); // merges with the phone's version from S3
    let merged = "1 phone\n2\n3\n4\n5 desk\n";
    assert_eq!(read(&w.desk, "M.md").as_deref(), Some(merged));
    w.phone_home(); // the computer's merged copy vs the phone's: merges again, same result
    w.phone_away();
    w.desk();
    w.agree();
    assert_eq!(read(&w.phone, "M.md").as_deref(), Some(merged));
    assert_eq!(notes(&w.phone), vec!["A.md", "M.md"]);
}

/// Pairing a phone that already synced with S3 (or adding S3 to a paired
/// phone): notes edited since don't turn into conflict copies.
#[test]
fn adding_a_second_route_later() {
    let mut w = World::new();
    write(&w.desk, "A.md", "one\n");
    write(&w.desk, "B.md", "bee\n");
    w.desk();
    w.phone_away(); // the phone used S3 only, until now
    write(&w.phone, "A.md", "one, edited on the phone\n");
    fs::remove_file(w.phone.join("B.md")).unwrap();
    w.phone_away();
    // The computer hasn't synced since. Now the phone pairs with it.
    let r = w.phone_home();
    assert_eq!(read(&w.desk, "A.md").as_deref(), Some("one, edited on the phone\n"));
    assert!(read(&w.desk, "B.md").is_none(), "{r:?}");
    w.desk();
    w.agree();
}
