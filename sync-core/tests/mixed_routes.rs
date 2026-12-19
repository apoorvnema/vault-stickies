//! Random orders of edits and syncs across every route the apps use:
//! the phone syncing with the computer (QR pairing) or with S3, and the
//! computer syncing with S3. Thousands of steps, many seeds. Afterwards
//! every copy must be the same, and no line anyone typed may be lost: it is
//! in the note, or in a conflict copy.
//!
//! (Obsidian's Remotely Sync isn't in here: it doesn't use this engine.)

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, SystemTime};

use tempfile::TempDir;
use vault_stickies_sync::remote::folder::{FolderRemote, PEER_PREFIX};
use vault_stickies_sync::remote::memory::MemoryRemote;
use vault_stickies_sync::{sync, sync_with_sibling, FsStore, Remote, SyncConfig, SyncReport, SyncState};

static CLOCK: AtomicI64 = AtomicI64::new(0);

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn write(dir: &Path, name: &str, text: &str) {
    let p = dir.join(name);
    fs::write(&p, text).unwrap();
    let t = SystemTime::now() - Duration::from_secs(86_400) + Duration::from_millis(CLOCK.fetch_add(1000, Ordering::SeqCst) as u64);
    fs::File::options().write(true).open(&p).unwrap().set_modified(t).unwrap();
}

fn notes(dir: &Path) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".md"))
        .map(|n| (n.clone(), fs::read_to_string(dir.join(&n)).unwrap()))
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
    cfg_phone_s3: SyncConfig,
    cfg_phone_peer: SyncConfig,
    cfg_desk: SyncConfig,
    conflicts: usize,
}

#[derive(Clone, Copy, Debug)]
enum Route {
    PhoneS3,
    PhoneHome,
    Desk,
}

impl World {
    fn new(password: &str) -> Self {
        let tmp = TempDir::new().unwrap();
        let phone = tmp.path().join("phone/Sticky");
        let desk = tmp.path().join("desk/Sticky");
        fs::create_dir_all(&phone).unwrap();
        fs::create_dir_all(&desk).unwrap();
        let side = tmp.path().join("side");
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
            cfg_phone_s3: SyncConfig::new("Sticky", password, "Phone", "s3"),
            cfg_phone_peer: SyncConfig::new(PEER_PREFIX, "", "Phone", "peer"),
            cfg_desk: SyncConfig::new("Sticky", password, "Desk", "s3|desk"),
            conflicts: 0,
        }
    }

    fn run(&mut self, r: Route) -> SyncReport {
        let rep = match r {
            Route::PhoneS3 => sync_with_sibling(
                &FsStore::new(&self.phone),
                &self.s3 as &dyn Remote,
                &self.cfg_phone_s3,
                &mut self.phone_s3,
                Some(&self.phone_peer),
            ),
            Route::PhoneHome => sync_with_sibling(
                &FsStore::new(&self.phone),
                &self.peer as &dyn Remote,
                &self.cfg_phone_peer,
                &mut self.phone_peer,
                Some(&self.phone_s3),
            ),
            Route::Desk => {
                let h = FolderRemote::load_history(&self.side);
                sync_with_sibling(&FsStore::new(&self.desk), &self.s3 as &dyn Remote, &self.cfg_desk, &mut self.desk_s3, Some(&h))
            }
        }
        .unwrap();
        self.conflicts += rep.conflicts.len();
        rep
    }

    /// Everyone syncs until nothing changes any more.
    fn settle(&mut self) {
        for _ in 0..10 {
            let mut changed = false;
            for r in [Route::Desk, Route::PhoneHome, Route::PhoneS3, Route::Desk, Route::PhoneHome] {
                let rep = self.run(r);
                changed |= !(rep.uploaded.is_empty()
                    && rep.downloaded.is_empty()
                    && rep.trashed_local.is_empty()
                    && rep.deleted_remote.is_empty());
            }
            if !changed {
                return;
            }
        }
        panic!("sync never settled");
    }

    /// Adds a line with a new token at a random place in a random note.
    fn edit(&mut self, rng: &mut Rng, on_phone: bool, token: &str) {
        let dir = if on_phone { &self.phone } else { &self.desk };
        let name = format!("N{}.md", rng.below(4));
        let text = fs::read_to_string(dir.join(&name)).unwrap_or_default();
        let mut lines: Vec<&str> = text.lines().collect();
        let at = rng.below(lines.len() + 1);
        lines.insert(at, token);
        write(dir, &name, &(lines.join("\n") + "\n"));
    }

    fn delete(&mut self, rng: &mut Rng, on_phone: bool) {
        let dir = if on_phone { &self.phone } else { &self.desk };
        let _ = fs::remove_file(dir.join(format!("N{}.md", rng.below(4))));
    }
}

fn shuffle_run(seed: u64, password: &str, deletes: bool) -> (usize, usize) {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut w = World::new(password);
    let mut typed = BTreeSet::new();
    let mut deleted_ever = false;
    for step in 0..150 {
        match rng.below(if deletes { 7 } else { 6 }) {
            0 | 1 => {
                let t = format!("line-{seed}-{step}");
                w.edit(&mut rng, true, &t);
                typed.insert(t);
            }
            2 | 3 => {
                let t = format!("line-{seed}-{step}");
                w.edit(&mut rng, false, &t);
                typed.insert(t);
            }
            4 => {
                let r = [Route::PhoneS3, Route::PhoneHome, Route::Desk][rng.below(3)];
                w.run(r);
            }
            5 => {
                // Bursts of syncing in a random order.
                for _ in 0..rng.below(4) {
                    let r = [Route::PhoneS3, Route::PhoneHome, Route::Desk][rng.below(3)];
                    w.run(r);
                }
            }
            _ => {
                let on_phone = rng.next().is_multiple_of(2);
                w.delete(&mut rng, on_phone);
                deleted_ever = true;
            }
        }
    }
    w.settle();

    let p = notes(&w.phone);
    let d = notes(&w.desk);
    assert_eq!(p, d, "seed {seed}: phone and computer differ");
    // And S3 agrees: a fresh device gets the same notes.
    let fresh = TempDir::new().unwrap();
    let mut st = SyncState::default();
    sync(&FsStore::new(fresh.path()), &w.s3 as &dyn Remote, &SyncConfig::new("Sticky", password, "New", "s3|new"), &mut st).unwrap();
    assert_eq!(notes(fresh.path()), p, "seed {seed}: S3 differs");

    if !deleted_ever {
        let all: String = p.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join("\n");
        let found: BTreeSet<&str> = all.lines().collect();
        for t in &typed {
            assert!(found.contains(t.as_str()), "seed {seed}: lost {t}");
        }
    }
    (w.conflicts, typed.len())
}

#[test]
fn random_orders_lose_nothing() {
    let (mut conflicts, mut lines) = (0, 0);
    for seed in 1..=60 {
        let (c, l) = shuffle_run(seed, if seed.is_multiple_of(2) { "pw" } else { "" }, false);
        conflicts += c;
        lines += l;
    }
    eprintln!("{lines} lines typed, {conflicts} conflict copies");
}

#[test]
fn random_orders_with_deletes_converge() {
    for seed in 100..=160 {
        shuffle_run(seed, "pw", true);
    }
}
