//! The car's long-term key for CarPlay's pairing: an Ed25519 key pair made
//! once and kept, with a pairing identifier, and the iPhones paired with it.
//! The iPhone learns the public half from CarPlayStartSession and the
//! receiver's mDNS record; pair-setup gives each side the other's public key,
//! and pair-verify then proves both hold their private halves.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use openssl::pkey::{Id, PKey, Private};
use serde::{Deserialize, Serialize};

use super::crypto::sign_ed25519;

pub struct LongTermKey {
    key: PKey<Private>,
    /// A UUID, as 6F1E0C2A-...: who the car is to the iPhones it pairs with.
    pub pairing_id: String,
    /// Where it is kept.
    path: PathBuf,
    /// The iPhones paired: their pairing identifiers and public keys, in hex.
    pairings: Mutex<BTreeMap<String, String>>,
}

/// The file's contents.
#[derive(Serialize, Deserialize)]
struct Kept {
    /// The private key's 32 bytes, in hex.
    private_key: String,
    pairing_id: String,
    #[serde(default)]
    pairings: BTreeMap<String, String>,
}

impl LongTermKey {
    /// The key kept at `path`, or a new one, which is then kept there.
    pub fn load_or_create(path: &Path) -> Result<Self, String> {
        let shown = path.display();
        match fs::read_to_string(path) {
            Ok(text) => {
                let kept: Kept =
                    serde_json::from_str(&text).map_err(|e| format!("{shown}: {e}"))?;
                let private = unhex(&kept.private_key).ok_or(format!("{shown}: no key"))?;
                let key = PKey::private_key_from_raw_bytes(&private, Id::ED25519)
                    .map_err(|e| format!("{shown}: {e}"))?;
                Ok(Self {
                    key,
                    pairing_id: kept.pairing_id,
                    path: path.into(),
                    pairings: Mutex::new(kept.pairings),
                })
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let made = Self::generate(path)?;
                made.keep().map_err(|e| format!("{shown}: {e}"))?;
                Ok(made)
            }
            Err(e) => Err(format!("{shown}: {e}")),
        }
    }

    fn generate(path: &Path) -> Result<Self, String> {
        let key = PKey::generate_ed25519().map_err(|e| e.to_string())?;
        let mut id = [0u8; 16];
        openssl::rand::rand_bytes(&mut id).map_err(|e| e.to_string())?;
        // A random (version 4) UUID.
        id[6] = (id[6] & 0x0F) | 0x40;
        id[8] = (id[8] & 0x3F) | 0x80;
        let id = hex(&id).to_uppercase();
        let pairing_id = format!(
            "{}-{}-{}-{}-{}",
            &id[..8],
            &id[8..12],
            &id[12..16],
            &id[16..20],
            &id[20..]
        );
        Ok(Self {
            key,
            pairing_id,
            path: path.into(),
            pairings: Mutex::default(),
        })
    }

    /// Only root reads it.
    fn keep(&self) -> std::io::Result<()> {
        let private = self.key.raw_private_key().map_err(std::io::Error::other)?;
        let kept = Kept {
            private_key: hex(&private),
            pairing_id: self.pairing_id.clone(),
            pairings: self.pairings.lock().unwrap().clone(),
        };
        if let Some(directory) = self.path.parent() {
            fs::create_dir_all(directory)?;
        }
        let partial = self.path.with_extension("tmp");
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&partial)?;
        file.write_all(serde_json::to_string(&kept)?.as_bytes())?;
        file.sync_all()?;
        fs::rename(partial, &self.path)
    }

    /// The public key's 32 bytes.
    pub fn public(&self) -> Vec<u8> {
        self.key.raw_public_key().unwrap_or_default()
    }

    /// As CarPlayStartSession and mDNS give it: lowercase hex.
    pub fn public_hex(&self) -> String {
        hex(&self.public())
    }

    /// The car's signature of `message`.
    pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>, String> {
        sign_ed25519(&self.key, message)
    }

    /// Keeps the iPhone `id` as paired, with its public key.
    pub fn pair(&self, id: &str, public: &[u8]) -> Result<(), String> {
        let previous = self.pairings.lock().unwrap().insert(id.into(), hex(public));
        self.keep().map_err(|e| {
            // Not kept, so not paired.
            let mut pairings = self.pairings.lock().unwrap();
            match previous {
                Some(previous) => pairings.insert(id.into(), previous),
                None => pairings.remove(id),
            };
            format!("{}: {e}", self.path.display())
        })
    }

    /// The public key of the paired iPhone `id`.
    pub fn paired(&self, id: &str) -> Option<Vec<u8>> {
        unhex(self.pairings.lock().unwrap().get(id)?)
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(text.get(at..at + 2)?, 16).ok())
        .collect()
}
