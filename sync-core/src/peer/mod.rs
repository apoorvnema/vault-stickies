//! Direct sync between a phone and a desktop on the same network.
//!
//! The desktop serves its notes folder ([`crate::remote::folder::FolderRemote`])
//! over HTTPS ([`server`], behind the `peer-server` feature); a phone syncs
//! with it through [`PeerRemote`], with the same engine it uses with a
//! server. The desktop's certificate is self-signed and pinned by its SHA-256
//! fingerprint, and every request carries a token made for that phone. Both
//! come from the pairing link ([`PairLink`]) the desktop shows as a QR code.

mod client;
#[cfg(feature = "peer-server")]
pub mod server;

pub use client::{Hello, PeerConfig, PeerRemote};

use crate::error::{Result, SyncError};

/// The mDNS service a desktop announces.
pub const SERVICE_TYPE: &str = "_vaultstickies._tcp.local.";
/// The port a desktop listens on when it is free.
pub const DEFAULT_PORT: u16 = 47321;

/// `vaultstickies://pair?...`: everything a phone needs to sync with a desktop.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PairLink {
    /// The desktop's name, for display.
    pub name: String,
    /// Stable id of the desktop (part of its fingerprint); matches its mDNS instance.
    pub id: String,
    /// SHA-256 of the desktop's certificate, hex.
    pub fingerprint: String,
    /// The phone's token.
    pub token: String,
    /// Where the desktop was listening: `192.168.1.5:47321`, ...
    pub addrs: Vec<String>,
}

fn enc(s: &str) -> String {
    crate::remote::encode_segment(s)
}

impl PairLink {
    pub fn to_link(&self) -> String {
        format!(
            "vaultstickies://pair?n={}&id={}&fp={}&t={}&a={}",
            enc(&self.name),
            enc(&self.id),
            enc(&self.fingerprint),
            enc(&self.token),
            enc(&self.addrs.join(","))
        )
    }

    pub fn parse(link: &str) -> Result<PairLink> {
        let bad = || SyncError::Other("This isn't a Vault Stickies pairing link.".into());
        let query = link.trim().strip_prefix("vaultstickies://pair?").ok_or_else(bad)?;
        let mut p = PairLink::default();
        for part in query.split('&') {
            let (k, v) = part.split_once('=').unwrap_or((part, ""));
            let v = percent_encoding::percent_decode_str(&v.replace('+', " ")).decode_utf8_lossy().into_owned();
            match k {
                "n" => p.name = v,
                "id" => p.id = v,
                "fp" => p.fingerprint = v.to_ascii_lowercase(),
                "t" => p.token = v,
                "a" => p.addrs = v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect(),
                _ => {}
            }
        }
        let hex = p.fingerprint.len() == 64 && p.fingerprint.bytes().all(|b| b.is_ascii_hexdigit());
        if !hex || p.token.is_empty() || p.addrs.is_empty() {
            return Err(bad());
        }
        Ok(p)
    }
}

/// The TLS crypto the peers use (ring: builds everywhere, Android included).
#[allow(deprecated)] // only post-quantum key exchange is missing; fine for pinned LAN links
pub(crate) fn provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// Lower-case hex.
pub(crate) fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_link_round_trip() {
        let p = PairLink {
            name: "Asha's PC & co".into(),
            id: "ab12cd34".into(),
            fingerprint: "a".repeat(64),
            token: "tok_-x".into(),
            addrs: vec!["192.168.1.5:47321".into(), "10.0.0.2:47321".into()],
        };
        let l = p.to_link();
        assert!(l.starts_with("vaultstickies://pair?n=Asha%27s%20PC%20%26%20co&"));
        assert_eq!(PairLink::parse(&l).unwrap(), p);
        assert!(PairLink::parse("vaultstickies://pair?n=x").is_err());
        assert!(PairLink::parse("https://example.com").is_err());
    }
}
