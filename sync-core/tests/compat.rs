//! Compatibility with the Remotely Sync plugin.
//!
//! `tests/fixtures/remotely-sync.json` was produced by the plugin's own
//! `encrypt.ts` and `metadataOnRemote.ts` (see `compat/gen-fixtures.mjs`).
//! This test reads it back, then writes `target/compat-rust-out.json` for the
//! other direction: `npm run verify` in `compat/` decrypts it with the plugin.

use base64::Engine;
use serde_json::Value;
use vault_stickies_sync::crypto;
use vault_stickies_sync::meta::{Deletion, RemoteMetadata};

fn b64(s: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD.decode(s).unwrap()
}

fn enc64(b: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(b)
}

fn fixture() -> Value {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/remotely-sync.json");
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

#[test]
fn reads_files_encrypted_by_the_plugin() {
    let f = fixture();
    let pw = f["password"].as_str().unwrap();
    for (i, file) in f["files"].as_array().unwrap().iter().enumerate() {
        let plain = b64(file["plain"].as_str().unwrap());
        let enc = b64(file["enc"].as_str().unwrap());
        assert_eq!(crypto::decrypt(&enc, pw).unwrap(), plain, "file {i}");
        assert!(crypto::decrypt(&enc, "wrong").is_err());
    }
}

#[test]
fn reads_names_encrypted_by_the_plugin() {
    let f = fixture();
    let pw = f["password"].as_str().unwrap();
    for n in f["names"].as_array().unwrap() {
        assert_eq!(crypto::decrypt_name(n["enc"].as_str().unwrap(), pw).unwrap(), n["plain"].as_str().unwrap());
    }
}

#[test]
fn reads_metadata_written_by_the_plugin() {
    let f = fixture();
    let pw = f["password"].as_str().unwrap();
    let want: Vec<Deletion> = serde_json::from_value(f["metadata"]["deletions"].clone()).unwrap();
    let m = RemoteMetadata::parse(f["metadata"]["text"].as_str().unwrap().as_bytes()).unwrap();
    assert_eq!(m.deletions, want);
    let dec = crypto::decrypt(&b64(f["metadata"]["enc"].as_str().unwrap()), pw).unwrap();
    assert_eq!(RemoteMetadata::parse(&dec).unwrap().deletions, want);
}

#[test]
fn writes_data_for_the_plugin_to_read() {
    let pw = "another password ✓";
    let texts = ["", "---\ncolor: pink\n---\nhello\n", "नमस्ते 🗒️\n"];
    let files: Vec<Value> = texts
        .iter()
        .map(|t| serde_json::json!({ "plain": enc64(t.as_bytes()), "enc": enc64(&crypto::encrypt(t.as_bytes(), pw)) }))
        .collect();
    let names: Vec<Value> = ["Sticky/", "Sticky/Groceries.md", "Sticky/नमस्ते 🗒️.md", ".stickies-rev"]
        .iter()
        .map(|n| serde_json::json!({ "plain": n, "enc": crypto::encrypt_name(n, pw) }))
        .collect();
    let mut meta = RemoteMetadata::default();
    meta.record_deletion("Sticky/Gone.md", 1_766_100_000_000);
    meta.record_deletion("Sticky/Also gone.md", 1_766_100_000_001);
    let text = String::from_utf8(meta.serialize(1_766_100_000_002)).unwrap();
    let out = serde_json::json!({
        "password": pw,
        "files": files,
        "names": names,
        "metadata": {
            "text": text,
            "enc": enc64(&crypto::encrypt(text.as_bytes(), pw)),
            "deletions": serde_json::to_value(&meta.deletions).unwrap(),
        }
    });
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/target");
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(format!("{dir}/compat-rust-out.json"), serde_json::to_vec_pretty(&out).unwrap()).unwrap();
}
