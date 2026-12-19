//! Direct sync with phones on the same network: the desktop serves its notes
//! folder to paired phones (sync-core's peer server), and pairs new phones
//! with a QR code. Only token hashes are stored; the token itself is shown
//! once, in the QR code.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use vault_stickies_sync::peer::server::{self, Gate, Identity, PeerServer, ServerOptions};
use vault_stickies_sync::peer::DEFAULT_PORT;
use vault_stickies_sync::remote::folder::FolderRemote;

/// A pairing link that no phone used expires after this long.
const PAIR_WINDOW_MS: i64 = 15 * 60_000;

#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
#[serde(default)]
pub struct PhoneSettings {
    /// Serve the notes folder to paired phones.
    pub enabled: bool,
    pub devices: Vec<Paired>,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
#[serde(default)]
pub struct Paired {
    pub id: String,
    /// The phone's name, as it says when it connects.
    pub name: String,
    pub token_hash: String,
    pub created: i64,
    /// None until the phone first connects (the pairing is still waiting).
    pub last_seen: Option<i64>,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Checks a token against the paired phones, noting the phone's name and
/// when it was last seen. Returns whether to allow it, and whether the list
/// changed enough to save.
pub fn check_token(devices: &mut Vec<Paired>, token: &str, name: &str, now: i64) -> (bool, bool) {
    // Pairings nobody used in time are dropped.
    let before = devices.len();
    devices.retain(|d| d.last_seen.is_some() || now - d.created < PAIR_WINDOW_MS);
    let mut changed = devices.len() != before;
    let hash = server::token_hash(token);
    let Some(d) = devices.iter_mut().find(|d| d.token_hash == hash) else { return (false, changed) };
    let name = name.trim();
    if !name.is_empty() && d.name != name {
        d.name = name.chars().take(60).collect();
        changed = true;
    }
    // Saved when first seen, and then at most once a minute.
    if d.last_seen.map(|t| now - t > 60_000).unwrap_or(true) {
        changed = true;
    }
    d.last_seen = Some(now);
    (true, changed)
}

/// What the Settings screen shows.
/// Where the phones' sync keeps its own files for `folder`, including the
/// history of what phones changed (see [`FolderRemote::load_history`]).
pub fn side_dir(cfg_dir: &Path, folder: &Path) -> PathBuf {
    cfg_dir.join("peer").join(server::folder_id(folder))
}

#[derive(Serialize, Clone, Debug)]
pub struct PhonesOut {
    pub enabled: bool,
    pub running: bool,
    pub port: Option<u16>,
    pub addrs: Vec<String>,
    pub devices: Vec<PhoneOut>,
    pub error: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct PhoneOut {
    pub id: String,
    pub name: String,
    pub last_seen: Option<i64>,
    pub waiting: bool,
}

#[derive(Serialize, Clone, Debug)]
pub struct PairOut {
    pub link: String,
    /// The link as a QR code (SVG).
    pub svg: String,
    pub addrs: Vec<String>,
}

/// Called (from the server's threads) when the paired list changed and should be saved.
pub type OnChange = dyn Fn(Vec<Paired>) + Send + Sync;

pub struct Phones {
    cfg_dir: PathBuf,
    devices: Arc<Mutex<Vec<Paired>>>,
    server: Mutex<Option<PeerServer>>,
    error: Mutex<Option<String>>,
    enabled: Mutex<bool>,
    on_change: Arc<OnChange>,
}

impl Phones {
    pub fn new(cfg_dir: PathBuf, settings: &PhoneSettings, on_change: Arc<OnChange>) -> Phones {
        Phones {
            cfg_dir,
            devices: Arc::new(Mutex::new(settings.devices.clone())),
            server: Mutex::new(None),
            error: Mutex::new(None),
            enabled: Mutex::new(settings.enabled),
            on_change,
        }
    }

    fn identity(&self) -> Result<Identity, String> {
        Identity::load_or_create(&self.cfg_dir).map_err(|e| e.to_string())
    }

    /// Starts, restarts or stops the server for `folder`.
    pub fn restart(&self, folder: &Path) {
        if let Some(s) = self.server.lock().unwrap().take() {
            s.stop();
        }
        *self.error.lock().unwrap() = None;
        if !*self.enabled.lock().unwrap() {
            return;
        }
        let res = self.identity().and_then(|id| {
            // The sync's own files, kept apart per notes folder.
            let side = side_dir(&self.cfg_dir, folder);
            let remote = Arc::new(FolderRemote::new(folder, side));
            let devices = self.devices.clone();
            let on_change = self.on_change.clone();
            let gate: Arc<Gate> = Arc::new(move |token: &str, name: &str| {
                let (ok, changed, list) = {
                    let mut d = devices.lock().unwrap();
                    let (ok, changed) = check_token(&mut d, token, name, now_ms());
                    (ok, changed, d.clone())
                };
                if changed {
                    on_change(list);
                }
                ok
            });
            let opts = ServerOptions { name: crate::cloud::default_device(), port: DEFAULT_PORT, advertise: true, public: true };
            PeerServer::start(&id, remote, gate, opts).map_err(|e| e.to_string())
        });
        match res {
            Ok(s) => *self.server.lock().unwrap() = Some(s),
            Err(e) => *self.error.lock().unwrap() = Some(format!("Couldn't start: {e}")),
        }
    }

    pub fn set_enabled(&self, on: bool, folder: &Path) {
        *self.enabled.lock().unwrap() = on;
        self.restart(folder);
    }

    pub fn settings(&self) -> PhoneSettings {
        PhoneSettings { enabled: *self.enabled.lock().unwrap(), devices: self.devices.lock().unwrap().clone() }
    }

    pub fn status(&self) -> PhonesOut {
        let now = now_ms();
        let srv = self.server.lock().unwrap();
        let devices = self
            .devices
            .lock()
            .unwrap()
            .iter()
            .filter(|d| d.last_seen.is_some() || now - d.created < PAIR_WINDOW_MS)
            .map(|d| PhoneOut { id: d.id.clone(), name: d.name.clone(), last_seen: d.last_seen, waiting: d.last_seen.is_none() })
            .collect();
        PhonesOut {
            enabled: *self.enabled.lock().unwrap(),
            running: srv.is_some(),
            port: srv.as_ref().map(|s| s.port()),
            addrs: srv.as_ref().map(|s| server::local_addrs(s.port())).unwrap_or_default(),
            devices,
            error: self.error.lock().unwrap().clone(),
        }
    }

    /// Makes a pairing link for a new phone.
    pub fn pair(&self) -> Result<PairOut, String> {
        let srv = self.server.lock().unwrap();
        let srv = srv.as_ref().ok_or("Turn on syncing with phones first.")?;
        let token = server::new_token();
        let link = srv.pair_link(&token, None);
        if link.addrs.is_empty() {
            return Err("This computer isn't on a local network (no Wi-Fi or Ethernet address).".into());
        }
        let list = {
            let mut d = self.devices.lock().unwrap();
            d.push(Paired {
                id: server::new_token()[..10].to_string(),
                name: "New phone".into(),
                token_hash: server::token_hash(&token),
                created: now_ms(),
                last_seen: None,
            });
            d.clone()
        };
        (self.on_change)(list);
        let text = link.to_link();
        let svg = qrcode::QrCode::new(text.as_bytes())
            .map_err(|e| e.to_string())?
            .render::<qrcode::render::svg::Color>()
            .min_dimensions(220, 220)
            .quiet_zone(true)
            .build();
        Ok(PairOut { link: text, svg, addrs: link.addrs })
    }

    pub fn unpair(&self, id: &str) {
        let list = {
            let mut d = self.devices.lock().unwrap();
            d.retain(|p| p.id != id);
            d.clone()
        };
        (self.on_change)(list);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vault_stickies_sync::peer::{PairLink, PeerConfig, PeerRemote};
    use vault_stickies_sync::{sync, FsStore, Remote, SyncConfig, SyncState};

    #[test]
    fn tokens_expire_unless_used() {
        let mut d = vec![Paired { id: "a".into(), name: "New phone".into(), token_hash: server::token_hash("t"), created: 0, last_seen: None }];
        assert_eq!(check_token(&mut d, "x", "P", 1000), (false, false));
        assert_eq!(check_token(&mut d, "t", "Pixel 9", 1000), (true, true));
        assert_eq!(d[0].name, "Pixel 9");
        // Seen again soon: allowed, nothing to save.
        assert_eq!(check_token(&mut d, "t", "Pixel 9", 2000), (true, false));
        // Used once: kept for good.
        assert_eq!(check_token(&mut d, "t", "", PAIR_WINDOW_MS * 10), (true, true));
        // An unused pairing expires.
        d.push(Paired { id: "b".into(), token_hash: server::token_hash("u"), created: 0, ..Default::default() });
        assert_eq!(check_token(&mut d, "u", "", PAIR_WINDOW_MS + 1), (false, true));
        assert_eq!(d.len(), 1);
    }

    #[test]
    fn pair_then_sync_then_unpair() {
        let tmp = tempfile::tempdir().unwrap();
        let notes = tmp.path().join("Notes");
        std::fs::create_dir_all(&notes).unwrap();
        std::fs::write(notes.join("Desk.md"), "desk").unwrap();
        let saved: Arc<Mutex<Vec<Vec<Paired>>>> = Arc::default();
        let s2 = saved.clone();
        let phones = Phones::new(tmp.path().join("cfg"), &PhoneSettings::default(), Arc::new(move |l| s2.lock().unwrap().push(l)));
        phones.restart(&notes);
        assert!(!phones.status().running, "off by default");
        assert!(phones.pair().is_err());
        phones.set_enabled(true, &notes);
        let st = phones.status();
        assert!(st.running, "{:?}", st.error);

        // Pairing needs a LAN address; the test talks to localhost instead.
        let srv_port = st.port.unwrap();
        let token = server::new_token();
        phones.devices.lock().unwrap().push(Paired {
            id: "p1".into(),
            name: "New phone".into(),
            token_hash: server::token_hash(&token),
            created: now_ms(),
            last_seen: None,
        });
        let id = Identity::load_or_create(&tmp.path().join("cfg")).unwrap();
        let link = PairLink { name: "x".into(), id: id.id(), fingerprint: id.fingerprint(), token: token.clone(), addrs: vec![format!("127.0.0.1:{srv_port}")] };
        let peer = PeerRemote::new(PeerConfig { addrs: link.addrs.clone(), fingerprint: link.fingerprint.clone(), token, device: "Pixel 9".into() });
        let hello = peer.hello().unwrap();
        assert_eq!(hello.folder, server::folder_id(&notes));
        let st = phones.status();
        assert_eq!(st.devices[0].name, "Pixel 9");
        assert!(!st.devices[0].waiting);
        assert_eq!(saved.lock().unwrap().last().unwrap()[0].name, "Pixel 9");

        let pdir = tmp.path().join("phone");
        std::fs::create_dir_all(&pdir).unwrap();
        let cfg = SyncConfig::new("Sticky", "", "Pixel 9", "peer");
        let r = sync(&FsStore::new(&pdir), &peer, &cfg, &mut SyncState::default()).unwrap();
        assert_eq!(r.downloaded, vec!["Desk.md"]);
        // The sync's own files are outside the notes folder.
        assert_eq!(std::fs::read_dir(&notes).unwrap().count(), 1);

        phones.unpair("p1");
        assert!(phones.status().devices.is_empty());
        assert!(peer.list("Sticky/").is_err());
        phones.set_enabled(false, &notes);
        assert!(!phones.status().running);
    }
}
