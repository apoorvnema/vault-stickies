//! Setting up a remote, shared by the desktop and Android apps: building it
//! from the settings form, reading Remotely Sync's "Export settings" link,
//! and the settings screen's "Test connection".

use serde::{Deserialize, Serialize};

use crate::engine::SyncConfig;
use crate::local::is_synced_name;
use crate::remote::s3::{S3Config, S3Remote};
use crate::remote::webdav::{WebdavConfig, WebdavRemote};
use crate::peer::{PeerConfig, PeerRemote};
use crate::remote::Remote;
use crate::SyncError;
#[cfg(test)]
use crate::crypto;

/// Where notes go when the folder isn't in an Obsidian vault.
pub const STANDALONE_VAULT: &str = "Vault Stickies";
pub const STANDALONE_PATH: &str = "Sticky";

/// A remote as the settings form describes it, secrets included.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct RemoteSettings {
    /// `"webdav"` or `"s3"`.
    pub backend: String,
    pub webdav_url: String,
    pub webdav_user: String,
    pub webdav_password: String,
    /// The WebDAV folder holding the vault (Remotely Sync's remote base
    /// directory, which defaults to the vault name).
    pub webdav_dir: String,
    pub s3_endpoint: String,
    pub s3_region: String,
    pub s3_bucket: String,
    pub s3_key_id: String,
    pub s3_secret: String,
    pub s3_path_style: bool,
    /// A paired computer (`"peer"`): its addresses, `host:port`, comma-separated.
    pub peer_addrs: String,
    /// SHA-256 of the computer's certificate, hex.
    pub peer_fingerprint: String,
    pub peer_token: String,
    /// This device's name, shown on the computer.
    pub peer_device: String,
}

/// The sync-state id for a paired computer: changes with its notes folder,
/// so the next sync merges both sides instead of reading the new folder's
/// missing notes as deletions.
pub fn peer_id(s: &RemoteSettings, hello: &crate::peer::Hello) -> String {
    format!("peer:{}|{}", s.peer_fingerprint, hello.folder)
}

/// Builds the client for a paired computer.
pub fn build_peer(s: &RemoteSettings) -> Result<PeerRemote, String> {
    let addrs: Vec<String> = s.peer_addrs.split(',').map(str::trim).filter(|a| !a.is_empty()).map(String::from).collect();
    if addrs.is_empty() || s.peer_fingerprint.len() != 64 || s.peer_token.is_empty() {
        return Err("Pair with your computer first: scan the QR code in the desktop app's Settings.".into());
    }
    Ok(PeerRemote::new(PeerConfig {
        addrs,
        fingerprint: s.peer_fingerprint.clone(),
        token: s.peer_token.clone(),
        device: s.peer_device.clone(),
    }))
}

/// Builds the remote and an id for it (used to tell remotes apart in the sync state).
pub fn build_remote(s: &RemoteSettings) -> Result<(Box<dyn Remote>, String), String> {
    match s.backend.as_str() {
        "webdav" => {
            let url = s.webdav_url.trim();
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                return Err("Enter the WebDAV server address, starting with https://".into());
            }
            let dir = s.webdav_dir.trim().to_string();
            let r = WebdavRemote::new(WebdavConfig {
                url: url.to_string(),
                username: s.webdav_user.trim().to_string(),
                password: s.webdav_password.clone(),
                base_dir: dir.clone(),
            });
            Ok((Box::new(r), format!("webdav:{}|{}", url.trim_end_matches('/'), dir)))
        }
        "s3" => {
            if s.s3_endpoint.trim().is_empty() || s.s3_bucket.trim().is_empty() {
                return Err("Enter the S3 endpoint and bucket.".into());
            }
            let region = if s.s3_region.trim().is_empty() { "us-east-1".to_string() } else { s.s3_region.trim().to_string() };
            let r = S3Remote::new(S3Config {
                endpoint: s.s3_endpoint.trim().to_string(),
                region,
                access_key_id: s.s3_key_id.trim().to_string(),
                secret_access_key: s.s3_secret.clone(),
                bucket: s.s3_bucket.trim().to_string(),
                path_style: s.s3_path_style,
            });
            Ok((Box::new(r), format!("s3:{}|{}", s.s3_endpoint.trim().trim_end_matches('/'), s.s3_bucket.trim())))
        }
        // Apps should prefer build_peer + peer_id, which follows the computer's notes folder.
        "peer" => Ok((Box::new(build_peer(s)?), format!("peer:{}", s.peer_fingerprint))),
        _ => Err("Choose WebDAV or S3.".into()),
    }
}

/// Tries the connection without changing anything.
pub fn test_connection(remote: &dyn Remote, cfg: &SyncConfig) -> Result<String, String> {
    let prefix = if cfg.folder.is_empty() { String::new() } else { format!("{}/", cfg.folder) };
    let count_notes = |keys: &mut dyn Iterator<Item = String>| {
        keys.filter(|k| k.strip_prefix(&prefix).map(is_synced_name).unwrap_or(false)).count()
    };
    if cfg.password.is_empty() {
        let found = remote.list(&prefix).map_err(|e| e.to_string())?;
        let n = count_notes(&mut found.into_iter().map(|e| e.key));
        if n == 0 {
            // Encrypted names hide folders: look at the whole remote once.
            let all = remote.list("").map_err(|e| e.to_string())?;
            let looks_encrypted = !all.is_empty()
                && all.iter().all(|e| e.key.len() >= 40 && !e.key.contains('.') && !e.key.trim_end_matches('/').contains('/'));
            if looks_encrypted {
                return Err("Connected, but the remote looks encrypted. Enter Remotely Sync's encryption password.".into());
            }
        }
        return Ok(format!("Connected. {} on the remote in {}.", plural(n, "note"), shown_folder(&cfg.folder)));
    }
    let cipher = cfg.cipher();
    let all = if cipher.is_rclone() && !prefix.is_empty() {
        remote.list(&cipher.encrypt_name(&prefix)).map_err(|e| e.to_string())?
    } else {
        remote.list("").map_err(|e| e.to_string())?
    };
    let mut ok = 0;
    let mut bad = 0;
    let mut names = Vec::new();
    for e in all.iter().take(300) {
        match cipher.decrypt_name(&e.key) {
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
    if ok == 0 && cipher.is_rclone() && !prefix.is_empty() && !remote.list("").map_err(|e| e.to_string())?.is_empty() {
        // Nothing under the notes folder's rclone name, but the remote isn't empty:
        // most likely a different password or encryption method.
        return Err("Connected, but no notes folder was found with this password and encryption method (rclone). Check both in the plugin's settings.".into());
    }
    let n = count_notes(&mut names.into_iter());
    Ok(format!("Connected (encrypted). {} on the remote in {}.", plural(n, "note"), shown_folder(&cfg.folder)))
}

fn plural(n: usize, w: &str) -> String {
    if n == 1 { format!("1 {w}") } else { format!("{n} {w}s") }
}

fn shown_folder(f: &str) -> String {
    if f.is_empty() { "the vault's top folder".into() } else { format!("“{f}”") }
}

/// What a Remotely Save or Remotely Sync settings link contains.
///
/// Remotely Sync exports everything in one link. Remotely Save exports parts:
/// "Basic And Advanced" (which service, the encryption password and method)
/// and one per service ("S3", "Webdav"...) with its connection. So each part
/// fills in only what it has, and the apps merge it into the form.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct ImportedRemote {
    /// `backend` is set when the link says which service; the connection
    /// fields only when [`ImportedRemote::connection`] is true.
    pub remote: RemoteSettings,
    /// The link has the service's connection (address, bucket, keys...).
    pub connection: bool,
    /// The encryption password (empty: not encrypted), when the link has it.
    pub e2e_password: Option<String>,
    /// The encryption method (`openssl-base64` or `rclone-base64`), when the link has it.
    pub e2e_method: Option<String>,
    /// The vault the link was exported from.
    pub vault: String,
    pub warnings: Vec<String>,
}

/// Reads a settings link from Remotely Save ("Export" under Import and
/// Export Settings) or Remotely Sync ("Export settings"):
/// `obsidian://remotely-save?func=settings&version=..&vault=..&data=<JSON>`
/// (or `remotely-sync`).
pub fn import_remotely_sync_link(link: &str) -> Result<ImportedRemote, String> {
    let link = link.trim();
    let not_link = "That isn't a Remotely Save or Remotely Sync settings link (use Export in the plugin's settings and copy the link).";
    let query = link.split_once('?').map(|x| x.1).ok_or(not_link)?;
    let mut data = None;
    let mut vault = String::new();
    let mut func = None;
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let v = percent_encoding::percent_decode_str(&v.replace('+', "%20")).decode_utf8_lossy().into_owned();
        match k {
            "data" => data = Some(v),
            "vault" => vault = v,
            "func" => func = Some(v),
            _ => {}
        }
    }
    if func.as_deref() != Some("settings") {
        return Err(not_link.into());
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
    let has = |section: &str| v[section].as_object().map(|o| !o.is_empty()).unwrap_or(false);

    let service = s(&["serviceType"]);
    let basics = v.get("serviceType").is_some() || v.get("password").is_some();
    // The service whose connection to read: the one the link says, else the only section it has.
    let section = if !service.is_empty() {
        service.clone()
    } else {
        ["s3", "webdav", "dropbox", "onedrive", "onedrivefull"].iter().find(|x| has(x)).map(|x| x.to_string()).unwrap_or_default()
    };

    let mut remote = RemoteSettings::default();
    let mut warnings = Vec::new();
    let mut connection = false;
    match section.as_str() {
        "webdav" => {
            remote.backend = "webdav".into();
            if has("webdav") {
                connection = true;
                remote.webdav_url = s(&["webdav", "address"]);
                remote.webdav_user = s(&["webdav", "username"]);
                remote.webdav_password = s(&["webdav", "password"]);
                let base = s(&["webdav", "remoteBaseDir"]);
                remote.webdav_dir = if base.is_empty() { vault.clone() } else { base };
                if s(&["webdav", "authType"]) == "digest" {
                    warnings.push("The plugin uses Digest login for this server; Vault Stickies uses Basic login, which most servers also accept.".into());
                }
            }
        }
        "s3" => {
            remote.backend = "s3".into();
            if has("s3") {
                connection = true;
                remote.s3_endpoint = s(&["s3", "s3Endpoint"]);
                remote.s3_region = s(&["s3", "s3Region"]);
                remote.s3_bucket = s(&["s3", "s3BucketName"]);
                remote.s3_key_id = s(&["s3", "s3AccessKeyID"]);
                remote.s3_secret = s(&["s3", "s3SecretAccessKey"]);
                remote.s3_path_style = v["s3"]["forcePathStyle"].as_bool().unwrap_or(false);
                if !s(&["s3", "remotePrefix"]).trim_matches('/').is_empty() {
                    warnings.push("The plugin stores this vault under a prefix in the bucket, which Vault Stickies doesn't support yet.".into());
                }
            }
        }
        "dropbox" | "onedrive" | "onedrivefull" => {
            return Err("Dropbox and OneDrive aren't supported yet. Use WebDAV or S3, or keep syncing through Obsidian.".into());
        }
        "" if basics => {}
        "" => return Err("The link has no settings Vault Stickies can use (WebDAV or S3).".into()),
        other => return Err(format!("“{other}” isn't supported yet. Use WebDAV or S3, or keep syncing through Obsidian.")),
    }

    let (e2e_password, e2e_method) = if basics {
        let pw = s(&["password"]);
        let method = s(&["encryptionMethod"]);
        // Remotely Sync has one method and doesn't write the field.
        let method = if method.is_empty() || method == "unknown" { crate::crypto::METHOD_OPENSSL.to_string() } else { method };
        if !pw.is_empty() && method != crate::crypto::METHOD_OPENSSL && method != crate::crypto::METHOD_RCLONE {
            return Err(format!("The encryption method “{method}” isn't supported."));
        }
        (Some(pw), Some(method))
    } else {
        (None, None)
    };

    let part = match remote.backend.as_str() { "s3" => "S3", "webdav" => "Webdav", _ => "S3 or Webdav" };
    if basics && !connection {
        warnings.push(format!("This link has the general settings and encryption. Now also import the “Export {part} Part” link for the connection."));
    } else if !basics {
        warnings.push("This link has the connection only. If the vault is encrypted, also import the “Export Basic And Advanced Part” link for the password.".into());
    }
    Ok(ImportedRemote { remote, connection, e2e_password, e2e_method, vault, warnings })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::memory::MemoryRemote;

    fn link(json: &str, vault: &str) -> String {
        let enc = |s: &str| percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string();
        format!("obsidian://remotely-sync?func=settings&version=0.4.49&vault={}&data={}", enc(vault), enc(json))
    }

    #[test]
    fn imports_webdav() {
        let json = r#"{"webdav":{"address":"https://dav.example.com/remote.php/dav/files/me","username":"me","password":"app pw","authType":"digest","remoteBaseDir":""},"password":"e2e","serviceType":"webdav"}"#;
        let i = import_remotely_sync_link(&link(json, "My Vault")).unwrap();
        assert_eq!(i.remote.backend, "webdav");
        assert_eq!(i.remote.webdav_dir, "My Vault", "plugin default: the vault name");
        assert_eq!(i.remote.webdav_password, "app pw");
        assert_eq!(i.e2e_password.as_deref(), Some("e2e"));
        assert_eq!(i.e2e_method.as_deref(), Some("openssl-base64"));
        assert!(i.connection);
        assert_eq!(i.vault, "My Vault");
        assert_eq!(i.warnings.len(), 1, "{:?}", i.warnings);
    }

    #[test]
    fn imports_s3_and_rejects_others() {
        let json = r#"{"s3":{"s3Endpoint":"https://x.r2.cloudflarestorage.com","s3Region":"auto","s3AccessKeyID":"AK","s3SecretAccessKey":"SK","s3BucketName":"vault","forcePathStyle":true},"password":"","serviceType":"s3"}"#;
        let i = import_remotely_sync_link(&link(json, "V")).unwrap();
        assert_eq!((i.remote.s3_bucket.as_str(), i.remote.s3_secret.as_str(), i.remote.s3_path_style), ("vault", "SK", true));
        assert!(import_remotely_sync_link("https://example.com/?a=b").is_err());
        assert!(import_remotely_sync_link(&link(r#"{"serviceType":"onedrive"}"#, "V")).unwrap_err().contains("OneDrive"));
    }

    #[test]
    fn imports_remotely_saves_parts() {
        let enc = |s: &str| percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string();
        let rs = |json: &str| format!("obsidian://remotely-save?func=settings&version=0.5.25&vault=Vault&data={}", enc(json));
        // "Export S3 Part": the connection only.
        let s3 = import_remotely_sync_link(&rs(r#"{"s3":{"s3Endpoint":"https://x.r2.cloudflarestorage.com","s3Region":"auto","s3AccessKeyID":"AK","s3SecretAccessKey":"SK","s3BucketName":"obsidian-vault","partsConcurrency":20,"forcePathStyle":true,"remotePrefix":"","useAccurateMTime":false,"reverseProxyNoSignUrl":"","generateFolderObject":false,"bypassCorsLocally":true}}"#)).unwrap();
        assert_eq!((s3.remote.backend.as_str(), s3.remote.s3_bucket.as_str(), s3.remote.s3_path_style, s3.connection), ("s3", "obsidian-vault", true, true));
        assert_eq!((s3.e2e_password.clone(), s3.e2e_method.clone()), (None, None));
        assert!(s3.warnings[0].contains("Basic And Advanced"));
        // "Export Basic And Advanced Part": service, password, method.
        let basic = import_remotely_sync_link(&rs(r#"{"password":"pw","serviceType":"s3","encryptionMethod":"rclone-base64","currLogLevel":"info","autoRunEveryMilliseconds":60000,"syncConfigDir":false}"#)).unwrap();
        assert_eq!((basic.remote.backend.as_str(), basic.connection), ("s3", false));
        assert_eq!((basic.e2e_password.as_deref(), basic.e2e_method.as_deref()), (Some("pw"), Some("rclone-base64")));
        assert!(basic.warnings[0].contains("Export S3 Part"));
        assert_eq!(basic.remote.s3_endpoint, "");
        // Other parts are refused with a reason.
        assert!(import_remotely_sync_link(&rs(r#"{"dropbox":{"accessToken":"t"}}"#)).unwrap_err().contains("Dropbox"));
    }

    #[test]
    fn builds_remotes_and_checks_fields() {
        let mut s = RemoteSettings { backend: "webdav".into(), webdav_url: "https://h/dav/".into(), webdav_dir: "V".into(), ..Default::default() };
        assert_eq!(build_remote(&s).unwrap().1, "webdav:https://h/dav|V");
        s.webdav_url = "h/dav".into();
        assert!(build_remote(&s).is_err());
        let s3 = RemoteSettings { backend: "s3".into(), s3_endpoint: "https://e".into(), ..Default::default() };
        assert!(build_remote(&s3).is_err());
        assert!(build_remote(&RemoteSettings::default()).is_err());
    }

    #[test]
    fn connection_test_messages() {
        let r = MemoryRemote::new();
        let cfg = SyncConfig::new("Sticky", "", "D", "x");
        assert_eq!(test_connection(&r, &cfg).unwrap(), "Connected. 0 notes on the remote in “Sticky”.");
        r.put("Sticky/A.md", b"a", 1).unwrap();
        assert_eq!(test_connection(&r, &cfg).unwrap(), "Connected. 1 note on the remote in “Sticky”.");

        let enc = MemoryRemote::new();
        enc.put(&crypto::encrypt_name("Sticky/A.md", "pw"), b"x", 1).unwrap();
        assert!(test_connection(&enc, &cfg).unwrap_err().contains("looks encrypted"));
        let with_pw = SyncConfig::new("Sticky", "pw", "D", "x");
        assert_eq!(test_connection(&enc, &with_pw).unwrap(), "Connected (encrypted). 1 note on the remote in “Sticky”.");
        let wrong = SyncConfig::new("Sticky", "nope", "D", "x");
        assert!(test_connection(&enc, &wrong).unwrap_err().contains("password"));
    }
}
