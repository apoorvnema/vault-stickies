//! Taking turns with Obsidian on the same device.
//!
//! When the app syncs a folder itself and Obsidian (Remotely Sync or Remotely
//! Save, through the Vault Stickies Bridge plugin) syncs the same vault on the
//! same device, the two must not run at the same time: both would read the
//! folder and the remote half-way through the other's changes, which makes
//! needless conflict copies. So each side writes a small flag file in the
//! notes folder while it syncs, and waits while the other one's flag is up.
//!
//! - The bridge writes [`BRIDGE_FLAG`] (`.stickies-sync.json`).
//! - The app writes [`APP_FLAG`] (`.stickies-app-sync.json`).
//!
//! If both start at the same moment, the app gives way: it raises its flag,
//! looks at the bridge's flag again, and lowers its own if Obsidian is
//! syncing. A flag older than [`STALE_MS`] is ignored, so a crash can't block
//! sync for good. Dot-files never sync, so the flags stay on this device.
//!
//! On the desktop, Obsidian lets the app go first: the bridge writes
//! [`APP_REQUEST`], the app syncs at once, and Obsidian syncs after it.

use serde::{Deserialize, Serialize};
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

pub const BRIDGE_FLAG: &str = ".stickies-sync.json";
pub const APP_FLAG: &str = ".stickies-app-sync.json";
/// Written by the bridge (desktop) just before Obsidian syncs: the app syncs
/// first, so Remotely Sync, which keeps the newest copy instead of merging,
/// only meets notes the app has already merged.
pub const APP_REQUEST: &str = ".stickies-app-sync-request.json";
/// A "syncing" flag not refreshed for this long is from a run that died.
pub const STALE_MS: i64 = 3 * 60 * 1000;

/// What the app writes in [`APP_FLAG`]. The bridge reads `enabled`, `syncing`
/// and `updated`; the rest is for its settings page.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct AppFlag {
    pub app: String,
    pub enabled: bool,
    pub backend: String,
    pub device: String,
    pub syncing: bool,
    pub updated: i64,
    pub last_ok: Option<i64>,
    pub last_error: Option<i64>,
}

#[derive(Deserialize, Default)]
struct BridgeFlag {
    #[serde(default)]
    syncing: bool,
    #[serde(default)]
    updated: i64,
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// True while Obsidian is syncing this folder (by the bridge's flag).
pub fn obsidian_syncing(dir: &Path, now: i64) -> bool {
    let Ok(text) = std::fs::read_to_string(dir.join(BRIDGE_FLAG)) else { return false };
    let f: BridgeFlag = serde_json::from_str(&text).unwrap_or_default();
    f.syncing && now - f.updated < STALE_MS && f.updated <= now + 60_000
}

/// Writes the app's flag (errors are ignored: it is only a courtesy).
pub fn write_app_flag(dir: &Path, flag: &AppFlag) {
    if let Ok(text) = serde_json::to_string_pretty(flag) {
        let tmp = dir.join(format!("{APP_FLAG}.tmp"));
        if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, dir.join(APP_FLAG)).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// Removes the app's flag: built-in sync was turned off.
pub fn clear_app_flag(dir: &Path) {
    let _ = std::fs::remove_file(dir.join(APP_FLAG));
}

/// How [`take_turn`] waits.
#[derive(Clone, Copy, Debug)]
pub struct Patience {
    pub poll: Duration,
    pub max_wait: Duration,
}

impl Default for Patience {
    fn default() -> Self {
        Patience { poll: Duration::from_secs(2), max_wait: Duration::from_secs(90) }
    }
}

/// Waits until Obsidian isn't syncing, then raises the app's flag
/// (`syncing: true`). Returns false if Obsidian was still syncing after
/// `max_wait`: then the app skips this run and tries again later.
/// `flag` is what to write; its `syncing` and `updated` are set here.
pub fn take_turn(dir: &Path, flag: &AppFlag, p: Patience) -> bool {
    let start = Instant::now();
    loop {
        while obsidian_syncing(dir, now_ms()) {
            if start.elapsed() >= p.max_wait {
                return false;
            }
            sleep(p.poll);
        }
        write_app_flag(dir, &AppFlag { syncing: true, updated: now_ms(), ..flag.clone() });
        // Both started at once? The app gives way.
        if !obsidian_syncing(dir, now_ms()) {
            return true;
        }
        write_app_flag(dir, &AppFlag { syncing: false, updated: now_ms(), ..flag.clone() });
        if start.elapsed() >= p.max_wait {
            return false;
        }
        sleep(p.poll);
    }
}

/// Lowers the app's flag after a run (`syncing: false`).
pub fn end_turn(dir: &Path, flag: &AppFlag) {
    write_app_flag(dir, &AppFlag { syncing: false, updated: now_ms(), ..flag.clone() });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bridge(dir: &Path, syncing: bool, updated: i64) {
        std::fs::write(dir.join(BRIDGE_FLAG), format!(r#"{{"vault":"V","syncing":{syncing},"updated":{updated}}}"#)).unwrap();
    }

    fn quick() -> Patience {
        Patience { poll: Duration::from_millis(20), max_wait: Duration::from_millis(300) }
    }

    fn read(dir: &Path) -> AppFlag {
        serde_json::from_str(&std::fs::read_to_string(dir.join(APP_FLAG)).unwrap()).unwrap()
    }

    #[test]
    fn no_bridge_means_go() {
        let d = tempfile::tempdir().unwrap();
        assert!(!obsidian_syncing(d.path(), now_ms()));
        let f = AppFlag { app: "Vault Stickies".into(), enabled: true, backend: "s3".into(), ..Default::default() };
        assert!(take_turn(d.path(), &f, quick()));
        assert!(read(d.path()).syncing);
        end_turn(d.path(), &f);
        let r = read(d.path());
        assert!(!r.syncing && r.enabled && r.backend == "s3");
        clear_app_flag(d.path());
        assert!(!d.path().join(APP_FLAG).exists());
    }

    #[test]
    fn stale_or_idle_flags_are_ignored() {
        let d = tempfile::tempdir().unwrap();
        bridge(d.path(), false, now_ms());
        assert!(!obsidian_syncing(d.path(), now_ms()));
        bridge(d.path(), true, now_ms() - STALE_MS - 1);
        assert!(!obsidian_syncing(d.path(), now_ms()));
        std::fs::write(d.path().join(BRIDGE_FLAG), "not json").unwrap();
        assert!(!obsidian_syncing(d.path(), now_ms()));
    }

    #[test]
    fn waits_while_obsidian_syncs() {
        let d = tempfile::tempdir().unwrap();
        bridge(d.path(), true, now_ms());
        assert!(obsidian_syncing(d.path(), now_ms()));
        // Still syncing after max_wait: skip this run, flag stays down.
        assert!(!take_turn(d.path(), &AppFlag::default(), quick()));
        assert!(!d.path().join(APP_FLAG).exists() || !read(d.path()).syncing);

        // Obsidian finishes while we wait.
        let dir = d.path().to_path_buf();
        let t = std::thread::spawn(move || {
            sleep(Duration::from_millis(100));
            bridge(&dir, false, now_ms());
        });
        let started = Instant::now();
        assert!(take_turn(d.path(), &AppFlag::default(), Patience { max_wait: Duration::from_secs(5), ..quick() }));
        assert!(started.elapsed() >= Duration::from_millis(90));
        assert!(read(d.path()).syncing);
        t.join().unwrap();
    }
}
