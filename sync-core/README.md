# vault-stickies-sync

The sync engine for Vault Stickies. It lets the apps sync the notes folder
on their own, without Obsidian, and stay compatible with the
[Remotely Sync](https://github.com/sboesen/remotely-sync) Obsidian plugin, so
Obsidian can keep syncing the same vault to the same remote.

This is phase 1 of the built-in sync plan: a Rust library with tests. The
desktop app (phase 2) and the Android app, through UniFFI (phase 2b), will
use it next.

## What it does

- **Backends:** WebDAV and S3-compatible storage (AWS, Cloudflare R2, MinIO,
  Backblaze B2...). Dropbox and OneDrive come later.
- **Same remote layout as Remotely Sync:**
  - **Paths:** WebDAV uses `<url>/<base dir or vault name>/Sticky/Note.md`. S3 uses `Sticky/Note.md` at the bucket root, with `x-amz-meta-modification_time`.
  - **Encryption:** the same as the plugin. PBKDF2-SHA256 with 20 000 rounds derives the key, AES-256-GCM encrypts, and the data is stored as `salt|iv|ciphertext`. Names are the whole path encrypted as base64url.
  - **Deletion history:** `_remotely-secure-metadata-on-remote.json`. The engine reads it, so it never re-uploads a note deleted in Obsidian. It adds its own deletions to it without dropping the plugin's.
- **Scope:** only top-level `*.md` files in the notes folder take part. The rest of the vault, dot-files, `.trash` and subfolders are never touched.
- **Three-way sync:** a note changed on one side is copied to the other side. When both sides changed, it is merged: frontmatter key by key (the later `updated:` wins), the body line by line, and checklists item by item (ticks, moves and new items on both sides combine). When the same lines changed, the remote version keeps the name and this device's version is saved as `Title (conflict <device> <time>).md`.
- **Deletes:**
  - A note deleted elsewhere goes to the folder's `.trash`, where the apps can restore it.
  - If one side edits a note while the other deletes it, the edit wins.
  - A remote that suddenly lists as completely empty stops the sync with an error, so a wrong setting can't move every note to the trash.
- **Cheap change check (`remote_changed`):** one request, for frequent polling. Unencrypted, it lists the notes folder. Encrypted, it reads a `.stickies-rev` marker that the apps rewrite on every push. Remotely Sync ignores dot-files, so it never syncs or deletes that marker.

```rust
use vault_stickies_sync::{sync, FsStore, SyncConfig, SyncState};
use vault_stickies_sync::remote::webdav::{WebdavConfig, WebdavRemote};

let remote = WebdavRemote::new(WebdavConfig {
    url: "https://dav.example.com/files/me".into(),
    username: "me".into(),
    password: "app-password".into(),
    base_dir: "My Vault".into(), // the plugin's remoteBaseDir, or the vault name
});
let local = FsStore::new("/path/to/My Vault/Sticky");
let cfg = SyncConfig::new("Sticky", /* encryption password */ "", "Laptop", "webdav:dav.example.com/My Vault");
let mut state = SyncState::load("sync-state.json".as_ref())?;
let report = sync(&local, &remote, &cfg, &mut state)?;
state.save("sync-state.json".as_ref())?;
```

Keep the state file outside the notes folder, in the app's own data folder.

## Direct sync with phones

`peer` lets a phone sync straight with a desktop on the same network, using
the same engine:

- **`remote::folder::FolderRemote`:** the desktop's notes folder seen as a
  remote. Notes are `Sticky/<name>.md`; the deletion history and change marker
  live in a side folder; a deleted note goes to `.trash`.
- **`peer::server`** (feature `peer-server`, desktop only): serves a
  `FolderRemote` over HTTPS. It has a self-signed certificate, per-phone
  bearer tokens, a long-poll `wait` endpoint for instant updates, and an mDNS
  announcement (`_vaultstickies._tcp`).
- **`peer::PeerRemote`:** the phone's client. It pins the desktop's
  certificate by SHA-256 fingerprint and tries each known address.
- **`peer::PairLink`:** the `vaultstickies://pair?...` link the desktop shows
  as a QR code.

## Tests

```sh
cargo test
```

- **Unit tests:** crypto, metadata, merge, the WebDAV XML parser, and S3 signing checked against AWS's documented SigV4 examples.
- **`tests/engine.rs`:** two and three devices with real folders and an in-memory remote. Covers merges, conflicts, deletes, edits that beat deletes, plugin deletion history, encryption, a wrong password, the empty-remote guard and the change check.
- **`tests/compat.rs`:** reads `tests/fixtures/remotely-sync.json`, which was made by **the plugin's own** `encrypt.ts` and `metadataOnRemote.ts`. It also writes `target/compat-rust-out.json` for the other direction:

  ```sh
  cd compat && npm install
  REMOTELY_SYNC_DIR=/path/to/remotely-sync npm run verify    # the plugin decrypts what Rust wrote
  REMOTELY_SYNC_DIR=/path/to/remotely-sync npm run fixtures  # regenerate the fixtures
  ```

- **Peer tests** (`cargo test --features peer-server`): a phone syncing over real HTTPS with the desktop's folder, long-poll wait, a wrong token, another computer's certificate, and a stopped server. The mDNS test is `#[ignore]`d because multicast isn't available everywhere; run it with `-- --ignored`.
- **`tests/live.rs`:** real servers. These tests are skipped unless the servers are given. CI runs them against WsgiDAV and moto:

  ```sh
  pip install wsgidav cheroot "moto[server]"
  moto_server -p 5055 &
  wsgidav --host 127.0.0.1 --port 8089 --root /tmp/dav --auth anonymous &
  VS_WEBDAV_URL=http://127.0.0.1:8089 \
  VS_S3_ENDPOINT=http://127.0.0.1:5055 VS_S3_BUCKET=vs-test VS_S3_KEY=test VS_S3_SECRET=test VS_S3_CREATE_BUCKET=1 \
  cargo test --test live -- --test-threads=1
  ```

## Known limits

- With encryption, a remote has to be listed whole, and each new name costs one PBKDF2 derivation, as in the plugin. Names are cached in the state file, so only new objects pay that cost.
- With encryption, the cheap change check only sees changes pushed by the apps. Changes made only by the Obsidian plugin show up at the next full sync.
- Remotely Sync keeps its own sync history inside Obsidian. When the app changes a file, the plugin sees a newer remote file and downloads it, which is correct but can mean one extra transfer.
