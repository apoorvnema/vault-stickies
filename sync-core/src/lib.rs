//! Sync engine for Vault Stickies.
//!
//! It syncs the notes folder with a remote (WebDAV or S3 for now) and writes
//! the remote in the same layout as the Remotely Sync Obsidian plugin: same
//! paths, same encryption, same deletion history. So the apps can sync on
//! their own and Obsidian can keep syncing the same vault to the same remote.
//!
//! ```no_run
//! use vault_stickies_sync::{sync, FsStore, SyncConfig, SyncState};
//! use vault_stickies_sync::remote::webdav::{WebdavConfig, WebdavRemote};
//!
//! let remote = WebdavRemote::new(WebdavConfig {
//!     url: "https://dav.example.com/files/me".into(),
//!     username: "me".into(),
//!     password: "secret".into(),
//!     base_dir: "My Vault".into(),
//! });
//! let local = FsStore::new("/path/to/My Vault/Sticky");
//! let cfg = SyncConfig::new("Sticky", "", "Laptop", "webdav:dav.example.com/My Vault");
//! let mut state = SyncState::load("sync-state.json".as_ref()).unwrap();
//! let report = sync(&local, &remote, &cfg, &mut state).unwrap();
//! state.save("sync-state.json".as_ref()).unwrap();
//! println!("{report:?}");
//! ```

mod checklist;
pub mod crypto;
pub mod engine;
pub mod error;
pub mod local;
pub mod merge;
pub mod meta;
pub mod peer;
pub mod rclone;
pub mod remote;
pub mod setup;
pub mod state;
pub mod turns;

pub use engine::{remote_changed, sync, sync_with_sibling, SyncConfig, SyncReport, REV_FILE};
pub use error::{Result, SyncError};
pub use local::{FsStore, LocalEntry, LocalStore};
pub use remote::{Remote, RemoteEntry};
pub use state::SyncState;
