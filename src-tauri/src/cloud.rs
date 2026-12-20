//! Built-in sync: the app syncs the notes folder with WebDAV or S3 itself,
//! through `vault-stickies-sync`, in the same remote layout as the Remotely
//! Sync Obsidian plugin. When it isn't set up, the app falls back to asking
//! Obsidian (Vault Stickies Bridge + Remotely Sync) as before.
//!
//! A background thread runs the syncs:
//! - a note changes in the folder: sync 2 s after the last change (at most
//!   15 s after the first, so constant typing still syncs);
//! - every `poll_secs` (30 s by default): one cheap request to see whether
//!   another device pushed something, and a full sync if so;
//! - every 10 minutes, and at start: a full sync regardless;
//! - the Sync button or tray item: right away.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use vault_stickies_sync::setup::{self, RemoteSettings};
use vault_stickies_sync::turns::{self, AppFlag, Patience};
use vault_stickies_sync::remote::folder::FolderRemote;
use vault_stickies_sync::{local::is_synced_name, remote_changed, sync_with_sibling, FsStore, Remote, SyncConfig, SyncReport, SyncState};

// ---------------------------------------------------------------- settings

/// Sync settings saved with the app's other settings. Passwords and keys are
/// not here: they live in the Windows Credential Manager (see [`Secrets`]).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct CloudSettings {
    /// `""` (off: use Obsidian if the bridge plugin is there), `"webdav"` or `"s3"`.
    pub backend: String,
    pub webdav_url: String,
    pub webdav_user: String,
    pub s3_endpoint: String,
    pub s3_region: String,
    pub s3_bucket: String,
    pub s3_key_id: String,
    pub s3_path_style: bool,
    /// WebDAV folder that holds the vault (Remotely Sync's "remote base dir").
    /// Empty: the vault's name, as the plugin does.
    pub remote_dir: String,
    /// The notes folder's path inside the vault. Empty: worked out from the
    /// notes folder (its path below the folder that has `.obsidian`).
    pub vault_path: String,
    /// Names conflict copies. Empty: the computer's name.
    pub device: String,
    /// How often to check for changes from other devices. 0: 30 s.
    pub poll_secs: u64,
    /// The plugin's encryption method: empty or `openssl-base64` (Remotely
    /// Sync), or `rclone-base64` (Remotely Save's default).
    pub e2e_method: String,
}

impl CloudSettings {
    pub fn enabled(&self) -> bool {
        matches!(self.backend.as_str(), "webdav" | "s3")
    }
}

/// Passwords and keys. In a command, `None` means "keep the saved one" and
/// an empty string means "remove it".
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Secrets {
    pub webdav_password: Option<String>,
    pub s3_secret: Option<String>,
    /// Remotely Sync's encryption password; must match the plugin's.
    pub e2e_password: Option<String>,
}

const SECRET_NAMES: [&str; 3] = ["webdav-password", "s3-secret", "e2e-password"];

/// Where secrets are kept. The app uses the OS credential store.
pub trait SecretStore: Send + Sync {
    fn get(&self, name: &str) -> Option<String>;
    fn set(&self, name: &str, value: &str) -> Result<(), String>;
    fn delete(&self, name: &str);
}

pub struct KeyringStore;

impl KeyringStore {
    fn entry(name: &str) -> Option<keyring::Entry> {
        keyring::Entry::new("Vault Stickies", name).ok()
    }
}

impl SecretStore for KeyringStore {
    fn get(&self, name: &str) -> Option<String> {
        Self::entry(name)?.get_password().ok().filter(|s| !s.is_empty())
    }
    fn set(&self, name: &str, value: &str) -> Result<(), String> {
        Self::entry(name).ok_or("The credential store is unavailable.")?.set_password(value).map_err(|e| e.to_string())
    }
    fn delete(&self, name: &str) {
        if let Some(e) = Self::entry(name) {
            let _ = e.delete_credential();
        }
    }
}

/// In memory, for tests.
#[cfg(test)]
#[derive(Default)]
pub struct MemorySecrets(pub Mutex<std::collections::HashMap<String, String>>);

#[cfg(test)]
impl SecretStore for MemorySecrets {
    fn get(&self, name: &str) -> Option<String> {
        self.0.lock().unwrap().get(name).cloned().filter(|s| !s.is_empty())
    }
    fn set(&self, name: &str, value: &str) -> Result<(), String> {
        self.0.lock().unwrap().insert(name.into(), value.into());
        Ok(())
    }
    fn delete(&self, name: &str) {
        self.0.lock().unwrap().remove(name);
    }
}

fn secret_values(s: &Secrets) -> [&Option<String>; 3] {
    [&s.webdav_password, &s.s3_secret, &s.e2e_password]
}

/// Saves the secrets that were given (see [`Secrets`]).
pub fn store_secrets(store: &dyn SecretStore, s: &Secrets) -> Result<(), String> {
    for (name, v) in SECRET_NAMES.iter().zip(secret_values(s)) {
        match v {
            None => {}
            Some(v) if v.is_empty() => store.delete(name),
            Some(v) => store.set(name, v)?,
        }
    }
    Ok(())
}

/// The secrets to use: the given ones, else the saved ones.
pub fn effective_secrets(store: &dyn SecretStore, given: &Secrets) -> Secrets {
    let pick = |v: &Option<String>, name: &str| match v {
        Some(v) => Some(v.clone()),
        None => store.get(name),
    };
    Secrets {
        webdav_password: pick(&given.webdav_password, SECRET_NAMES[0]),
        s3_secret: pick(&given.s3_secret, SECRET_NAMES[1]),
        e2e_password: pick(&given.e2e_password, SECRET_NAMES[2]),
    }
}

/// Which secrets are saved, for the settings form (never the values).
pub fn saved_secret_flags(store: &dyn SecretStore) -> [bool; 3] {
    SECRET_NAMES.map(|n| store.get(n).is_some())
}

// ---------------------------------------------------------------- where the notes are in the vault

/// The vault the notes belong to, and the notes folder's path inside it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VaultPlace {
    /// The Obsidian vault's name, or "Vault Stickies" when the folder isn't in a vault.
    pub vault_name: String,
    /// e.g. `Sticky`, with `/` separators.
    pub vault_path: String,
    pub in_vault: bool,
}

pub use setup::{STANDALONE_PATH, STANDALONE_VAULT};

pub fn vault_place(notes_folder: &Path) -> VaultPlace {
    for root in notes_folder.ancestors().skip(1) {
        if root.join(".obsidian").is_dir() {
            let rel = notes_folder.strip_prefix(root).unwrap_or(Path::new(""));
            let vault_path = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/");
            let vault_name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            return VaultPlace { vault_name, vault_path, in_vault: true };
        }
    }
    // A vault's own root used as the notes folder.
    if notes_folder.join(".obsidian").is_dir() {
        let vault_name = notes_folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        return VaultPlace { vault_name, vault_path: String::new(), in_vault: true };
    }
    VaultPlace { vault_name: STANDALONE_VAULT.into(), vault_path: STANDALONE_PATH.into(), in_vault: false }
}

pub fn default_device() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Desktop".into())
}

// ---------------------------------------------------------------- a sync job

/// Everything one sync needs.
pub struct Job {
    pub local_dir: PathBuf,
    pub cfg: SyncConfig,
    pub remote: Box<dyn Remote>,
    pub state_path: PathBuf,
    /// "webdav", "s3"...: shown to the Obsidian bridge in the app's flag.
    pub backend: String,
    /// The history paired phones left in this folder (their direct sync),
    /// so a copy on the server that is merely behind isn't a conflict.
    pub peer_history: Option<PathBuf>,
}

/// Builds the remote and engine settings from saved settings and secrets.
pub fn make_job(notes_folder: &Path, cs: &CloudSettings, secrets: &Secrets, state_path: &Path) -> Result<Job, String> {
    let place = vault_place(notes_folder);
    let vault_path = if cs.vault_path.trim().is_empty() { place.vault_path.clone() } else { cs.vault_path.trim().trim_matches('/').to_string() };
    let base_dir = if cs.remote_dir.trim().is_empty() { place.vault_name.clone() } else { cs.remote_dir.trim().to_string() };
    let device = if cs.device.trim().is_empty() { default_device() } else { cs.device.trim().to_string() };
    let password = secrets.e2e_password.clone().unwrap_or_default();

    if !cs.enabled() {
        return Err("Sync is off.".into());
    }
    let (remote, remote_id) = setup::build_remote(&RemoteSettings {
        backend: cs.backend.clone(),
        webdav_url: cs.webdav_url.clone(),
        webdav_user: cs.webdav_user.clone(),
        webdav_password: secrets.webdav_password.clone().unwrap_or_default(),
        webdav_dir: base_dir,
        s3_endpoint: cs.s3_endpoint.clone(),
        s3_region: cs.s3_region.clone(),
        s3_bucket: cs.s3_bucket.clone(),
        s3_key_id: cs.s3_key_id.clone(),
        s3_secret: secrets.s3_secret.clone().unwrap_or_default(),
        s3_path_style: cs.s3_path_style,
        ..Default::default()
    })?;
    // The local folder is part of the identity too: pointing the app at
    // another folder must not make the old folder's notes look deleted.
    let remote_id = format!("{remote_id}|{}", notes_folder.display());
    Ok(Job {
        local_dir: notes_folder.to_path_buf(),
        cfg: SyncConfig::new(&vault_path, &password, &device, &remote_id).with_method(&cs.e2e_method),
        remote,
        state_path: state_path.to_path_buf(),
        backend: cs.backend.clone(),
        peer_history: None,
    })
}

/// Tries the connection without changing anything, for the "Test" button.
pub fn test_connection(job: &Job) -> Result<String, String> {
    setup::test_connection(&*job.remote, &job.cfg)
}

// ---------------------------------------------------------------- Remotely Sync settings import

/// What a Remotely Sync settings link fills in. Nothing is saved until the
/// settings form is saved.
#[derive(Serialize, Debug, PartialEq)]
pub struct Imported {
    pub settings: CloudSettings,
    pub secrets: Secrets,
    pub warnings: Vec<String>,
}

/// Reads the link from Remotely Sync's "Export settings" (QR code) into the
/// form, keeping the settings the link doesn't have.
pub fn import_remotely_sync(link: &str, current: &CloudSettings) -> Result<Imported, String> {
    let i = setup::import_remotely_sync_link(link)?;
    let r = i.remote;
    let mut out = current.clone();
    let mut secrets = Secrets::default();
    if !r.backend.is_empty() {
        out.backend = r.backend.clone();
    }
    // Remotely Save exports in parts: take only what this link has.
    if i.connection && r.backend == "webdav" {
        out.webdav_url = r.webdav_url;
        out.webdav_user = r.webdav_user;
        out.remote_dir = r.webdav_dir;
        secrets.webdav_password = Some(r.webdav_password);
    } else if i.connection {
        out.s3_endpoint = r.s3_endpoint;
        out.s3_region = r.s3_region;
        out.s3_bucket = r.s3_bucket;
        out.s3_key_id = r.s3_key_id;
        out.s3_path_style = r.s3_path_style;
        secrets.s3_secret = Some(r.s3_secret);
    }
    if let Some(m) = i.e2e_method {
        out.e2e_method = m;
    }
    secrets.e2e_password = i.e2e_password;
    Ok(Imported { settings: out, secrets, warnings: i.warnings })
}

// ---------------------------------------------------------------- when to sync

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Trigger {
    /// A note in the folder changed.
    LocalChange,
    /// The Sync button, the tray, or new settings.
    Now,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    Sync,
    Poll,
    Wait,
}

/// Decides when to sync. Pure, so it can be tested with made-up times.
#[derive(Debug)]
pub struct Scheduler {
    pub debounce: Duration,
    pub max_wait: Duration,
    pub poll: Duration,
    pub full_every: Duration,
    due: Option<Instant>,
    first_change: Option<Instant>,
    last_poll: Instant,
    last_full: Instant,
}

impl Scheduler {
    pub fn new(now: Instant, poll: Duration) -> Self {
        Scheduler {
            debounce: Duration::from_secs(2),
            max_wait: Duration::from_secs(15),
            poll,
            full_every: Duration::from_secs(600),
            due: Some(now), // sync at start
            first_change: None,
            last_poll: now,
            last_full: now,
        }
    }

    pub fn on(&mut self, t: Trigger, now: Instant) {
        match t {
            Trigger::Now => {
                self.due = Some(now);
            }
            Trigger::LocalChange => {
                let first = *self.first_change.get_or_insert(now);
                let at = (now + self.debounce).min(first + self.max_wait);
                // An earlier "sync now" stays earlier.
                self.due = Some(self.due.map(|d| if d <= now { d } else { at }).unwrap_or(at));
            }
        }
    }

    /// How long to sleep before asking [`Scheduler::next`] again.
    pub fn wait(&self, now: Instant) -> Duration {
        let mut at = (self.last_poll + self.poll).min(self.last_full + self.full_every);
        if let Some(d) = self.due {
            at = at.min(d);
        }
        at.saturating_duration_since(now)
    }

    pub fn next(&mut self, now: Instant) -> Action {
        if self.due.map(|d| d <= now).unwrap_or(false) || now >= self.last_full + self.full_every {
            self.due = None;
            self.first_change = None;
            self.last_full = now;
            self.last_poll = now;
            return Action::Sync;
        }
        if now >= self.last_poll + self.poll {
            self.last_poll = now;
            return Action::Poll;
        }
        Action::Wait
    }
}

// ---------------------------------------------------------------- the worker

/// What the Sync button shows. Same field names as the bridge plugin's
/// `.stickies-sync.json`, plus `source` and `message`.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub source: String,
    pub syncing: bool,
    pub updated: i64,
    pub last_ok: Option<i64>,
    pub last_error: Option<i64>,
    pub message: Option<String>,
    pub device: String,
}

/// What the worker needs from the app.
pub trait Host: Send + Sync + 'static {
    /// The current job, or `None` when sync is off.
    fn job(&self) -> Option<Result<Job, String>>;
    fn status_changed(&self, status: &Status);
    /// How often to check the remote for changes from other devices.
    fn poll(&self) -> Duration;
    fn notes_changed(&self);
}

enum Msg {
    Trigger(Trigger),
    #[cfg_attr(not(test), allow(dead_code))]
    Stop,
}

pub struct CloudSync {
    tx: Sender<Msg>,
    status: Arc<Mutex<Status>>,
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

impl CloudSync {
    pub fn start(host: Arc<dyn Host>) -> Self {
        let (tx, rx) = channel::<Msg>();
        let status = Arc::new(Mutex::new(Status { source: "app".into(), ..Default::default() }));
        let st = status.clone();
        std::thread::Builder::new()
            .name("cloud-sync".into())
            .spawn(move || {
                let mut sched = Scheduler::new(Instant::now(), host.poll());
                loop {
                    sched.poll = host.poll();
                    let wait = sched.wait(Instant::now());
                    match rx.recv_timeout(wait) {
                        Ok(Msg::Trigger(t)) => sched.on(t, Instant::now()),
                        Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                        Err(RecvTimeoutError::Timeout) => {}
                    }
                    // Take every message already waiting before deciding.
                    while let Ok(m) = rx.try_recv() {
                        match m {
                            Msg::Trigger(t) => sched.on(t, Instant::now()),
                            Msg::Stop => return,
                        }
                    }
                    let skipped = match sched.next(Instant::now()) {
                        Action::Wait => false,
                        Action::Sync => run_sync(&*host, &st, false),
                        Action::Poll => run_sync(&*host, &st, true),
                    };
                    if skipped {
                        // Obsidian was syncing the whole time: try again soon.
                        sched.on(Trigger::LocalChange, Instant::now());
                    }
                }
            })
            .expect("start sync thread");
        CloudSync { tx, status }
    }

    pub fn trigger(&self, t: Trigger) {
        let _ = self.tx.send(Msg::Trigger(t));
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn stop(&self) {
        let _ = self.tx.send(Msg::Stop);
    }
}

fn set_status(host: &dyn Host, st: &Mutex<Status>, f: impl FnOnce(&mut Status)) {
    let s = {
        let mut s = st.lock().unwrap();
        f(&mut s);
        s.updated = now_ms();
        s.clone()
    };
    host.status_changed(&s);
}

const WAITING: &str = "Waiting for Obsidian to finish syncing…";

/// One sync (or, with `poll_only`, a cheap check first). Returns true when
/// it gave way to Obsidian and didn't sync.
fn run_sync(host: &dyn Host, st: &Mutex<Status>, poll_only: bool) -> bool {
    let job = match host.job() {
        None => return false,
        Some(Err(msg)) => {
            set_status(host, st, |s| {
                s.syncing = false;
                s.last_error = Some(now_ms());
                s.message = Some(msg);
            });
            return false;
        }
        Some(Ok(j)) => j,
    };
    let mut state = SyncState::load(&job.state_path).unwrap_or_default();
    {
        let mut s = st.lock().unwrap();
        s.device = job.cfg.device.clone();
        if s.last_ok.is_none() {
            s.last_ok = state.last_sync;
        }
    }
    if poll_only {
        match remote_changed(&*job.remote, &job.cfg, &state) {
            Ok(false) => {
                // Checked and up to date: that counts as synced.
                set_status(host, st, |s| {
                    s.last_ok = Some(now_ms());
                    if s.last_error.is_some() {
                        s.last_error = None;
                        s.message = None;
                    }
                });
                return false;
            }
            Ok(true) => {}
            Err(e) => {
                // Offline etc.: say so, but quietly try again at the next poll.
                set_status(host, st, |s| {
                    s.last_error = Some(now_ms());
                    s.message = Some(e.to_string());
                });
                return false;
            }
        }
    }
    // Take turns with Obsidian syncing the same folder on this device.
    let flag = {
        let s = st.lock().unwrap();
        AppFlag {
            app: "Vault Stickies".into(),
            enabled: true,
            backend: job.backend.clone(),
            device: job.cfg.device.clone(),
            last_ok: s.last_ok,
            last_error: s.last_error,
            ..Default::default()
        }
    };
    if turns::obsidian_syncing(&job.local_dir, turns::now_ms()) {
        set_status(host, st, |s| s.message = Some(WAITING.into()));
    }
    if !turns::take_turn(&job.local_dir, &flag, Patience::default()) {
        return true;
    }
    set_status(host, st, |s| {
        s.syncing = true;
        if s.message.as_deref() == Some(WAITING) {
            s.message = None;
        }
    });
    let store = FsStore::new(&job.local_dir);
    let history = job.peer_history.as_deref().map(FolderRemote::load_history);
    let result = sync_with_sibling(&store, &*job.remote, &job.cfg, &mut state, history.as_ref());
    // Save even after an error: what did sync is remembered.
    let saved = state.save(&job.state_path);
    let ok = result.is_ok();
    turns::end_turn(&job.local_dir, &AppFlag {
        last_ok: if ok { Some(now_ms()) } else { flag.last_ok },
        last_error: if ok { None } else { Some(now_ms()) },
        ..flag
    });
    match result {
        Ok(report) => {
            if report.changed_local() {
                host.notes_changed();
            }
            set_status(host, st, |s| {
                s.syncing = false;
                s.last_ok = Some(now_ms());
                s.message = summary(&report).or_else(|| saved.err().map(|e| format!("Couldn't save sync state: {e}")));
                if s.message.is_none() {
                    s.last_error = None;
                }
            });
        }
        Err(e) => set_status(host, st, |s| {
            s.syncing = false;
            s.last_error = Some(now_ms());
            s.message = Some(e.to_string());
        }),
    }
    false
}

/// A short note for the button's tooltip, only when there is something to say.
pub fn summary(r: &SyncReport) -> Option<String> {
    let mut parts = Vec::new();
    if !r.conflicts.is_empty() {
        parts.push(format!("Kept both versions of a note edited in two places: {}", r.conflicts.join(", ")));
    }
    if !r.trashed_local.is_empty() {
        parts.push(format!("Moved to Trash (deleted on another device): {}", r.trashed_local.join(", ")));
    }
    if parts.is_empty() { None } else { Some(parts.join(". ")) }
}

/// True for folder events that should start a sync.
pub fn is_note_event(path: &Path) -> bool {
    path.file_name().map(|n| is_synced_name(&n.to_string_lossy())).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduler_debounces_and_caps() {
        let t0 = Instant::now();
        let mut s = Scheduler::new(t0, Duration::from_secs(30));
        assert_eq!(s.next(t0), Action::Sync, "sync at start");
        assert_eq!(s.next(t0), Action::Wait);
        assert_eq!(s.wait(t0), Duration::from_secs(30));

        // Typing: each change pushes the sync 2 s out...
        let at = |ms| t0 + Duration::from_millis(ms);
        s.on(Trigger::LocalChange, at(1000));
        assert_eq!(s.wait(at(1000)), Duration::from_secs(2));
        s.on(Trigger::LocalChange, at(2500));
        assert_eq!(s.next(at(3000)), Action::Wait);
        assert_eq!(s.next(at(4500)), Action::Sync);

        // ...but never more than 15 s after the first change.
        for i in 0..29 {
            s.on(Trigger::LocalChange, at(10_000 + i * 500));
        }
        assert_eq!(s.wait(at(24_000)), Duration::from_secs(1));
        assert_eq!(s.next(at(24_500)), Action::Wait);
        assert_eq!(s.next(at(25_000)), Action::Sync, "capped at first change + 15 s");
    }

    #[test]
    fn scheduler_polls_and_runs_full_syncs() {
        let t0 = Instant::now();
        let mut s = Scheduler::new(t0, Duration::from_secs(30));
        s.next(t0);
        let at = |secs| t0 + Duration::from_secs(secs);
        assert_eq!(s.next(at(29)), Action::Wait);
        assert_eq!(s.next(at(30)), Action::Poll);
        assert_eq!(s.next(at(31)), Action::Wait);
        assert_eq!(s.next(at(60)), Action::Poll);
        assert_eq!(s.next(at(600)), Action::Sync, "full sync every 10 min");
        s.on(Trigger::Now, at(601));
        assert_eq!(s.wait(at(601)), Duration::ZERO);
        assert_eq!(s.next(at(601)), Action::Sync);
        // A local change does not delay a pending "sync now".
        s.on(Trigger::Now, at(700));
        s.on(Trigger::LocalChange, at(700));
        assert_eq!(s.next(at(700)), Action::Sync);
    }

    #[test]
    fn finds_the_vault() {
        let tmp = std::env::temp_dir().join(format!("vs-place-{}", std::process::id()));
        let notes = tmp.join("My Vault").join("Areas").join("Sticky");
        std::fs::create_dir_all(&notes).unwrap();
        assert_eq!(vault_place(&notes).vault_name, STANDALONE_VAULT);
        std::fs::create_dir_all(tmp.join("My Vault").join(".obsidian")).unwrap();
        assert_eq!(
            vault_place(&notes),
            VaultPlace { vault_name: "My Vault".into(), vault_path: "Areas/Sticky".into(), in_vault: true }
        );
        assert_eq!(vault_place(&tmp.join("My Vault")).vault_path, "");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn link(json: &str, vault: &str) -> String {
        let enc = |s: &str| percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string();
        format!("obsidian://remotely-sync?func=settings&version=0.4.49&vault={}&data={}", enc(vault), enc(json))
    }

    #[test]
    fn imports_webdav_settings_from_the_plugin() {
        let json = r#"{"webdav":{"address":"https://dav.example.com/remote.php/dav/files/me","username":"me","password":"app pw","authType":"basic","manualRecursive":false,"depth":"auto_1","remoteBaseDir":""},"s3":{},"password":"e2e","serviceType":"webdav"}"#;
        let i = import_remotely_sync(&link(json, "My Vault"), &CloudSettings::default()).unwrap();
        assert_eq!(i.settings.backend, "webdav");
        assert_eq!(i.settings.webdav_url, "https://dav.example.com/remote.php/dav/files/me");
        assert_eq!(i.settings.webdav_user, "me");
        assert_eq!(i.settings.remote_dir, "My Vault", "plugin default: the vault name");
        assert_eq!(i.secrets.webdav_password.as_deref(), Some("app pw"));
        assert_eq!(i.secrets.e2e_password.as_deref(), Some("e2e"));
        assert!(i.warnings.is_empty());
    }

    #[test]
    fn imports_s3_settings_from_the_plugin() {
        let json = r#"{"s3":{"s3Endpoint":"https://abc.r2.cloudflarestorage.com","s3Region":"auto","s3AccessKeyID":"AK","s3SecretAccessKey":"SK","s3BucketName":"vault","forcePathStyle":true,"disableS3MetadataSync":false},"password":"","serviceType":"s3"}"#;
        let i = import_remotely_sync(&link(json, "V"), &CloudSettings { poll_secs: 45, ..Default::default() }).unwrap();
        assert_eq!(i.settings.backend, "s3");
        assert_eq!(i.settings.s3_bucket, "vault");
        assert!(i.settings.s3_path_style);
        assert_eq!(i.settings.poll_secs, 45, "keeps settings the link doesn't have");
        assert_eq!(i.secrets.s3_secret.as_deref(), Some("SK"));
        assert_eq!(i.secrets.e2e_password.as_deref(), Some(""), "no encryption: clears a saved password");
    }

    #[test]
    fn imports_remotely_saves_two_parts_one_after_another() {
        let enc = |s: &str| percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string();
        let rs = |json: &str| format!("obsidian://remotely-save?func=settings&version=0.5.25&vault=V&data={}", enc(json));
        let s3 = import_remotely_sync(&rs(r#"{"s3":{"s3Endpoint":"https://e","s3Region":"auto","s3AccessKeyID":"AK","s3SecretAccessKey":"SK","s3BucketName":"b","forcePathStyle":true}}"#), &CloudSettings::default()).unwrap();
        assert_eq!((s3.settings.backend.as_str(), s3.settings.s3_bucket.as_str()), ("s3", "b"));
        assert_eq!(s3.secrets.e2e_password, None, "the S3 part keeps the saved password");
        let basic = import_remotely_sync(&rs(r#"{"password":"pw","serviceType":"s3","encryptionMethod":"rclone-base64"}"#), &s3.settings).unwrap();
        assert_eq!(basic.settings.s3_bucket, "b", "keeps the connection from the first part");
        assert_eq!(basic.settings.e2e_method, "rclone-base64");
        assert_eq!(basic.secrets.e2e_password.as_deref(), Some("pw"));
        assert_eq!(basic.secrets.s3_secret, None);
    }

    #[test]
    fn import_rejects_other_links() {
        assert!(import_remotely_sync("https://example.com", &CloudSettings::default()).is_err());
        let json = r#"{"serviceType":"dropbox","password":""}"#;
        let e = import_remotely_sync(&link(json, "V"), &CloudSettings::default()).unwrap_err();
        assert!(e.contains("Dropbox"));
    }

    #[test]
    fn secrets_keep_clear_and_fall_back() {
        let store = MemorySecrets::default();
        store_secrets(&store, &Secrets { webdav_password: Some("a".into()), e2e_password: Some("b".into()), ..Default::default() }).unwrap();
        assert_eq!(saved_secret_flags(&store), [true, false, true]);
        // None keeps, "" clears.
        store_secrets(&store, &Secrets { e2e_password: Some(String::new()), ..Default::default() }).unwrap();
        assert_eq!(saved_secret_flags(&store), [true, false, false]);
        let eff = effective_secrets(&store, &Secrets { s3_secret: Some("typed".into()), ..Default::default() });
        assert_eq!(eff.webdav_password.as_deref(), Some("a"));
        assert_eq!(eff.s3_secret.as_deref(), Some("typed"));
        assert_eq!(eff.e2e_password, None);
    }

    #[test]
    fn job_paths_follow_the_plugin() {
        let tmp = std::env::temp_dir().join(format!("vs-job-{}", std::process::id()));
        let notes = tmp.join("Vault X").join("Sticky");
        std::fs::create_dir_all(tmp.join("Vault X").join(".obsidian")).unwrap();
        std::fs::create_dir_all(&notes).unwrap();
        let cs = CloudSettings { backend: "webdav".into(), webdav_url: "https://h/dav".into(), device: "PC".into(), ..Default::default() };
        let j = make_job(&notes, &cs, &Secrets::default(), &tmp.join("s.json")).unwrap();
        assert_eq!(j.cfg.folder, "Sticky");
        assert_eq!(j.cfg.remote_id, format!("webdav:https://h/dav|Vault X|{}", notes.display()));
        assert_eq!(j.cfg.device, "PC");
        assert!(make_job(&notes, &CloudSettings { backend: "webdav".into(), ..Default::default() }, &Secrets::default(), &tmp).is_err());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn note_events() {
        assert!(is_note_event(Path::new("C:/v/Sticky/Groceries.md")));
        assert!(!is_note_event(Path::new("C:/v/Sticky/.Groceries.md.sync-tmp")));
        assert!(!is_note_event(Path::new("C:/v/Sticky/.stickies-sync.json")));
        assert!(!is_note_event(Path::new("C:/v/Sticky/image.png")));
    }

    // ------------------------------------------------ the worker, end to end

    use vault_stickies_sync::remote::memory::MemoryRemote;
    use vault_stickies_sync::RemoteEntry;

    struct Shared(Arc<MemoryRemote>);
    impl Remote for Shared {
        fn list(&self, p: &str) -> vault_stickies_sync::Result<Vec<RemoteEntry>> { self.0.list(p) }
        fn stat(&self, k: &str) -> vault_stickies_sync::Result<Option<RemoteEntry>> { self.0.stat(k) }
        fn get(&self, k: &str) -> vault_stickies_sync::Result<Vec<u8>> { self.0.get(k) }
        fn put(&self, k: &str, d: &[u8], m: i64) -> vault_stickies_sync::Result<RemoteEntry> { self.0.put(k, d, m) }
        fn delete(&self, k: &str) -> vault_stickies_sync::Result<()> { self.0.delete(k) }
    }

    struct TestHost {
        dir: PathBuf,
        remote: Arc<MemoryRemote>,
        name: &'static str,
        enabled: std::sync::atomic::AtomicBool,
        statuses: Mutex<Vec<Status>>,
        changed: std::sync::atomic::AtomicUsize,
    }

    impl Host for TestHost {
        fn job(&self) -> Option<Result<Job, String>> {
            if !self.enabled.load(std::sync::atomic::Ordering::SeqCst) {
                return None;
            }
            Some(Ok(Job {
                local_dir: self.dir.join("notes"),
                cfg: SyncConfig::new("Sticky", "pw", self.name, "test"),
                remote: Box::new(Shared(self.remote.clone())),
                state_path: self.dir.join("state.json"),
                backend: "test".into(),
                peer_history: None,
            }))
        }
        fn status_changed(&self, s: &Status) {
            self.statuses.lock().unwrap().push(s.clone());
        }
        fn poll(&self) -> Duration {
            Duration::from_millis(300)
        }
        fn notes_changed(&self) {
            self.changed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn host(name: &'static str, remote: &Arc<MemoryRemote>) -> Arc<TestHost> {
        let dir = std::env::temp_dir().join(format!("vs-worker-{name}-{}-{}", std::process::id(), now_ms()));
        std::fs::create_dir_all(dir.join("notes")).unwrap();
        Arc::new(TestHost {
            dir,
            remote: remote.clone(),
            name,
            enabled: true.into(),
            statuses: Mutex::new(vec![]),
            changed: 0.into(),
        })
    }

    fn wait_for(what: &str, secs: u64, f: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            if f() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("timed out waiting for {what}");
    }

    #[test]
    fn worker_syncs_two_desktops() {
        let remote = Arc::new(MemoryRemote::new());
        let a = host("A", &remote);
        let b = host("B", &remote);
        std::fs::write(a.dir.join("notes/Hello.md"), "from A\n").unwrap();

        let wa = CloudSync::start(a.clone());
        wait_for("A's first sync", 10, || wa.status().last_ok.is_some());
        assert!(a.statuses.lock().unwrap().iter().any(|s| s.syncing), "shows Syncing… while it runs");
        assert_eq!(wa.status().device, "A");

        // B starts and gets the note at its first sync.
        let wb = CloudSync::start(b.clone());
        wait_for("note on B", 10, || std::fs::read_to_string(b.dir.join("notes/Hello.md")).ok().as_deref() == Some("from A\n"));
        // The file lands before the sync finishes and tells the board, so wait for that too.
        wait_for("board told to refresh", 10, || b.changed.load(std::sync::atomic::Ordering::SeqCst) >= 1);

        // B edits; the watcher would send LocalChange. A sees it at its next poll.
        std::fs::write(b.dir.join("notes/Hello.md"), "edited on B\n").unwrap();
        wb.trigger(Trigger::LocalChange);
        wait_for("edit on A", 15, || std::fs::read_to_string(a.dir.join("notes/Hello.md")).ok().as_deref() == Some("edited on B\n"));

        // Turning sync off makes the worker idle.
        a.enabled.store(false, std::sync::atomic::Ordering::SeqCst);
        // A poll may already be running: let it finish before counting.
        std::thread::sleep(Duration::from_millis(1000));
        wait_for("A idle", 10, || !wa.status().syncing);
        let n = a.statuses.lock().unwrap().len();
        wa.trigger(Trigger::Now);
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(a.statuses.lock().unwrap().len(), n);

        wa.stop();
        wb.stop();
        for h in [&a, &b] {
            let _ = std::fs::remove_dir_all(&h.dir);
        }
    }

    #[test]
    fn worker_waits_for_obsidian() {
        let remote = Arc::new(MemoryRemote::new());
        let a = host("Obs", &remote);
        let notes = a.dir.join("notes");
        std::fs::write(notes.join("Hello.md"), "hi\n").unwrap();
        let bridge = |syncing: bool| {
            let body = format!(r#"{{"vault":"V","syncing":{syncing},"updated":{}}}"#, now_ms());
            std::fs::write(notes.join(turns::BRIDGE_FLAG), body).unwrap();
        };
        bridge(true);
        let w = CloudSync::start(a.clone());
        std::thread::sleep(Duration::from_millis(1500));
        assert!(remote.list("").unwrap().is_empty(), "nothing uploaded while Obsidian syncs");
        assert_eq!(w.status().message.as_deref(), Some(WAITING));
        bridge(false);
        wait_for("sync after Obsidian", 10, || w.status().last_ok.is_some());
        assert!(!remote.list("").unwrap().is_empty());
        assert_eq!(w.status().message, None);
        let flag: AppFlag = serde_json::from_str(&std::fs::read_to_string(notes.join(turns::APP_FLAG)).unwrap()).unwrap();
        assert!(flag.enabled && !flag.syncing && flag.last_ok.is_some() && flag.backend == "test");
        w.stop();
        let _ = std::fs::remove_dir_all(&a.dir);
    }

    #[test]
    fn worker_reports_errors() {
        struct Broken;
        impl Host for Broken {
            fn job(&self) -> Option<Result<Job, String>> { Some(Err("Enter the S3 endpoint and bucket.".into())) }
            fn status_changed(&self, _: &Status) {}
            fn poll(&self) -> Duration { Duration::from_secs(60) }
            fn notes_changed(&self) {}
        }
        let w = CloudSync::start(Arc::new(Broken));
        wait_for("error status", 5, || w.status().last_error.is_some());
        assert_eq!(w.status().message.as_deref(), Some("Enter the S3 endpoint and bucket."));
        w.stop();
    }
}
