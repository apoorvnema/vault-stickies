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
use vault_stickies_sync::remote::s3::{S3Config, S3Remote};
use vault_stickies_sync::remote::webdav::{WebdavConfig, WebdavRemote};
use vault_stickies_sync::{crypto, local::is_synced_name, remote_changed, sync, FsStore, Remote, SyncConfig, SyncError, SyncReport, SyncState};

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

pub const STANDALONE_VAULT: &str = "Vault Stickies";
pub const STANDALONE_PATH: &str = "Sticky";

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
}

/// Builds the remote and engine settings from saved settings and secrets.
pub fn make_job(notes_folder: &Path, cs: &CloudSettings, secrets: &Secrets, state_path: &Path) -> Result<Job, String> {
    let place = vault_place(notes_folder);
    let vault_path = if cs.vault_path.trim().is_empty() { place.vault_path.clone() } else { cs.vault_path.trim().trim_matches('/').to_string() };
    let base_dir = if cs.remote_dir.trim().is_empty() { place.vault_name.clone() } else { cs.remote_dir.trim().to_string() };
    let device = if cs.device.trim().is_empty() { default_device() } else { cs.device.trim().to_string() };
    let password = secrets.e2e_password.clone().unwrap_or_default();

    let (remote, remote_id): (Box<dyn Remote>, String) = match cs.backend.as_str() {
        "webdav" => {
            let url = cs.webdav_url.trim();
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                return Err("Enter the WebDAV server address, starting with https://".into());
            }
            let r = WebdavRemote::new(WebdavConfig {
                url: url.to_string(),
                username: cs.webdav_user.trim().to_string(),
                password: secrets.webdav_password.clone().unwrap_or_default(),
                base_dir: base_dir.clone(),
            });
            (Box::new(r), format!("webdav:{}|{}", url.trim_end_matches('/'), base_dir))
        }
        "s3" => {
            if cs.s3_endpoint.trim().is_empty() || cs.s3_bucket.trim().is_empty() {
                return Err("Enter the S3 endpoint and bucket.".into());
            }
            let region = if cs.s3_region.trim().is_empty() { "us-east-1".to_string() } else { cs.s3_region.trim().to_string() };
            let r = S3Remote::new(S3Config {
                endpoint: cs.s3_endpoint.trim().to_string(),
                region,
                access_key_id: cs.s3_key_id.trim().to_string(),
                secret_access_key: secrets.s3_secret.clone().unwrap_or_default(),
                bucket: cs.s3_bucket.trim().to_string(),
                path_style: cs.s3_path_style,
            });
            (Box::new(r), format!("s3:{}|{}", cs.s3_endpoint.trim().trim_end_matches('/'), cs.s3_bucket.trim()))
        }
        _ => return Err("Sync is off.".into()),
    };
    // The local folder is part of the identity too: pointing the app at
    // another folder must not make the old folder's notes look deleted.
    let remote_id = format!("{remote_id}|{}", notes_folder.display());
    Ok(Job {
        local_dir: notes_folder.to_path_buf(),
        cfg: SyncConfig::new(&vault_path, &password, &device, &remote_id),
        remote,
        state_path: state_path.to_path_buf(),
    })
}

/// Tries the connection without changing anything, for the "Test" button.
pub fn test_connection(job: &Job) -> Result<String, String> {
    let prefix = if job.cfg.folder.is_empty() { String::new() } else { format!("{}/", job.cfg.folder) };
    let count_notes = |keys: &mut dyn Iterator<Item = String>| {
        keys.filter(|k| k.strip_prefix(&prefix).map(is_synced_name).unwrap_or(false)).count()
    };
    if job.cfg.password.is_empty() {
        let found = job.remote.list(&prefix).map_err(|e| e.to_string())?;
        let n = count_notes(&mut found.into_iter().map(|e| e.key));
        if n == 0 {
            // Encrypted names hide folders: look at the whole remote once.
            let all = job.remote.list("").map_err(|e| e.to_string())?;
            let looks_encrypted = !all.is_empty()
                && all.iter().all(|e| e.key.len() >= 40 && !e.key.contains('.') && !e.key.trim_end_matches('/').contains('/'));
            if looks_encrypted {
                return Err("Connected, but the remote looks encrypted. Enter Remotely Sync's encryption password.".into());
            }
        }
        return Ok(format!("Connected. {} on the remote in {}.", plural(n, "note"), shown_folder(&job.cfg.folder)));
    }
    let all = job.remote.list("").map_err(|e| e.to_string())?;
    let mut ok = 0;
    let mut bad = 0;
    let mut names = Vec::new();
    for e in all.iter().take(300) {
        match crypto::decrypt_name(&e.key, &job.cfg.password) {
            Ok(n) => {
                ok += 1;
                names.push(n);
            }
            Err(_) => bad += 1,
        }
    }
    if ok == 0 && bad > 0 {
        return Err(SyncError::WrongPassword.to_string());
    }
    let n = count_notes(&mut names.into_iter());
    Ok(format!("Connected (encrypted). {} on the remote in {}.", plural(n, "note"), shown_folder(&job.cfg.folder)))
}

fn plural(n: usize, w: &str) -> String {
    if n == 1 { format!("1 {w}") } else { format!("{n} {w}s") }
}

fn shown_folder(f: &str) -> String {
    if f.is_empty() { "the vault's top folder".into() } else { format!("“{f}”") }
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

/// Reads the link from Remotely Sync's "Export settings" (QR code):
/// `obsidian://remotely-sync?func=settings&version=..&vault=..&data=<JSON>`.
pub fn import_remotely_sync(link: &str, current: &CloudSettings) -> Result<Imported, String> {
    let link = link.trim();
    let query = link.split_once('?').map(|x| x.1).ok_or("That isn't a Remotely Sync settings link.")?;
    let mut data = None;
    let mut vault = None;
    let mut func = None;
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let v = percent_encoding::percent_decode_str(&v.replace('+', "%20")).decode_utf8_lossy().into_owned();
        match k {
            "data" => data = Some(v),
            "vault" => vault = Some(v),
            "func" => func = Some(v),
            _ => {}
        }
    }
    if func.as_deref() != Some("settings") {
        return Err("That isn't a Remotely Sync settings link (use “Export settings” in the plugin).".into());
    }
    let data = data.ok_or("The link has no settings in it.")?;
    let v: serde_json::Value = serde_json::from_str(&data).map_err(|_| "The settings in the link are damaged.".to_string())?;
    let s = |path: &[&str]| -> String {
        let mut cur = &v;
        for p in path {
            cur = &cur[*p];
        }
        cur.as_str().unwrap_or("").to_string()
    };

    let mut out = current.clone();
    let mut secrets = Secrets::default();
    let mut warnings = Vec::new();
    match s(&["serviceType"]).as_str() {
        "webdav" => {
            out.backend = "webdav".into();
            out.webdav_url = s(&["webdav", "address"]);
            out.webdav_user = s(&["webdav", "username"]);
            secrets.webdav_password = Some(s(&["webdav", "password"]));
            let base = s(&["webdav", "remoteBaseDir"]);
            out.remote_dir = if base.is_empty() { vault.clone().unwrap_or_default() } else { base };
            if s(&["webdav", "authType"]) == "digest" {
                warnings.push("Remotely Sync uses Digest login for this server; Vault Stickies uses Basic login, which most servers also accept.".into());
            }
        }
        "s3" => {
            out.backend = "s3".into();
            out.s3_endpoint = s(&["s3", "s3Endpoint"]);
            out.s3_region = s(&["s3", "s3Region"]);
            out.s3_bucket = s(&["s3", "s3BucketName"]);
            out.s3_key_id = s(&["s3", "s3AccessKeyID"]);
            out.s3_path_style = v["s3"]["forcePathStyle"].as_bool().unwrap_or(false);
            secrets.s3_secret = Some(s(&["s3", "s3SecretAccessKey"]));
        }
        "dropbox" | "onedrive" => {
            return Err("Dropbox and OneDrive aren't supported yet. Use WebDAV or S3, or keep syncing through Obsidian.".into());
        }
        other => return Err(format!("Unknown sync service “{other}” in the link.")),
    }
    secrets.e2e_password = Some(s(&["password"]));
    Ok(Imported { settings: out, secrets, warnings })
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
                    match sched.next(Instant::now()) {
                        Action::Wait => {}
                        Action::Sync => run_sync(&*host, &st, false),
                        Action::Poll => run_sync(&*host, &st, true),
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

/// One sync (or, with `poll_only`, a cheap check first).
fn run_sync(host: &dyn Host, st: &Mutex<Status>, poll_only: bool) {
    let job = match host.job() {
        None => return,
        Some(Err(msg)) => {
            set_status(host, st, |s| {
                s.syncing = false;
                s.last_error = Some(now_ms());
                s.message = Some(msg);
            });
            return;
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
                return;
            }
            Ok(true) => {}
            Err(e) => {
                // Offline etc.: say so, but quietly try again at the next poll.
                set_status(host, st, |s| {
                    s.last_error = Some(now_ms());
                    s.message = Some(e.to_string());
                });
                return;
            }
        }
    }
    set_status(host, st, |s| s.syncing = true);
    let store = FsStore::new(&job.local_dir);
    let result = sync(&store, &*job.remote, &job.cfg, &mut state);
    // Save even after an error: what did sync is remembered.
    let saved = state.save(&job.state_path);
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
        assert!(b.changed.load(std::sync::atomic::Ordering::SeqCst) >= 1, "board told to refresh");

        // B edits; the watcher would send LocalChange. A sees it at its next poll.
        std::fs::write(b.dir.join("notes/Hello.md"), "edited on B\n").unwrap();
        wb.trigger(Trigger::LocalChange);
        wait_for("edit on A", 15, || std::fs::read_to_string(a.dir.join("notes/Hello.md")).ok().as_deref() == Some("edited on B\n"));

        // Turning sync off makes the worker idle.
        a.enabled.store(false, std::sync::atomic::Ordering::SeqCst);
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
