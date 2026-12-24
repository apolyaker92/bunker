//! New versions of the client, as the server offers them.
//!
//! Anyone can run a server, and the client runs what it gets from one. So it only takes installers signed with the
//! key that belongs to `public.key`, and only newer ones than itself.

use ring::digest::{Context, SHA256};
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use std::io::Read;

pub const PUBLIC_KEY: &str = include_str!("../public.key");

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Offer {
    pub version: String,
    pub size: u64,
    pub sha256: String,
    pub signature: String,
}

impl Offer {
    pub fn sign(key: &str, version: &str, mut installer: impl Read) -> Result<Self, Box<dyn std::error::Error>> {
        let key = Ed25519KeyPair::from_pkcs8(&bytes(key).ok_or("This is not a key")?).map_err(|e| e.to_string())?;
        number(version).ok_or("A version is three numbers, like 1.2.3")?;
        let (mut sum, mut size, mut part) = (Sum::default(), 0, vec![0; 64 << 10]);
        loop {
            match installer.read(&mut part)? {
                0 => break,
                n => {
                    sum.add(&part[..n]);
                    size += n as u64;
                }
            }
        }
        let mut offer = Self {
            version: version.into(),
            size,
            sha256: sum.done(),
            signature: String::new(),
        };
        offer.signature = hex(key.sign(offer.signed().as_bytes()).as_ref());
        Ok(offer)
    }

    /// Whether the owner of the key made this, and it is newer than `ours`.
    pub fn is_good(&self, public_key: &str, ours: &str) -> bool {
        let (Some(key), Some(signature)) = (bytes(public_key), bytes(&self.signature)) else {
            return false;
        };
        let newer = number(&self.version).is_some_and(|new| number(ours).is_some_and(|ours| new > ours));
        newer
            && UnparsedPublicKey::new(&ED25519, key)
                .verify(self.signed().as_bytes(), &signature)
                .is_ok()
    }

    /// With the version, or an old installer could be offered as a new one.
    fn signed(&self) -> String {
        format!("bunker for windows\n{}\n{}\n{}", self.version, self.size, self.sha256)
    }
}

pub struct Sum(Context);

impl Default for Sum {
    fn default() -> Self {
        Self(Context::new(&SHA256))
    }
}

impl Sum {
    pub fn add(&mut self, part: &[u8]) {
        self.0.update(part);
    }
    pub fn done(self) -> String {
        hex(self.0.finish().as_ref())
    }
}

/// A new secret key.
pub fn new_key() -> Result<String, Box<dyn std::error::Error>> {
    let key = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).map_err(|e| e.to_string())?;
    Ok(hex(key.as_ref()))
}

pub fn public(key: &str) -> Option<String> {
    let key = Ed25519KeyPair::from_pkcs8(&bytes(key)?).ok()?;
    Some(hex(key.public_key().as_ref()))
}

fn number(version: &str) -> Option<[u32; 3]> {
    let all: Vec<u32> = version.split('.').map(|n| n.parse().ok()).collect::<Option<_>>()?;
    all.try_into().ok()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn bytes(hex: &str) -> Option<Vec<u8>> {
    let hex = hex.trim().as_bytes();
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    hex.chunks(2)
        .map(|two| u8::from_str_radix(std::str::from_utf8(two).ok()?, 16).ok())
        .collect()
}

#[test]
fn only_what_the_key_signed_counts() {
    let (key, other) = (new_key().unwrap(), new_key().unwrap());
    let trusted = public(&key).unwrap();
    let good = Offer::sign(&key, "1.10.0", &b"program"[..]).unwrap();
    assert!(good.is_good(&trusted, "1.9.3"));
    for ours in ["1.10.0", "1.10.1", "2.0.0", "odd"] {
        assert!(!good.is_good(&trusted, ours), "{ours}");
    }
    assert!(!good.is_good(&public(&other).unwrap(), "1.9.3"));
    let bad = [
        Offer {
            version: "9.0.0".into(),
            ..good.clone()
        },
        Offer {
            size: 8,
            ..good.clone()
        },
        Offer {
            sha256: "00".repeat(32),
            ..good.clone()
        },
        Offer {
            signature: "é".into(),
            ..good.clone()
        },
        Offer {
            signature: String::new(),
            ..good.clone()
        },
    ];
    for bad in bad {
        assert!(!bad.is_good(&trusted, "1.9.3"), "{bad:?}");
    }
    assert!(Offer::sign(&key, "1.0", &b""[..]).is_err());
    assert_eq!(bytes(PUBLIC_KEY).map(|k| k.len()), Some(32));
}
