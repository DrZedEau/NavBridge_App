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
    phones: Mutex<Phones>,
}

/// Keep the original identifier-to-key map readable by older versions.
#[derive(Clone, Default, Serialize, Deserialize)]
struct Phones {
    #[serde(default)]
    pairings: BTreeMap<String, String>,
    /// CarPlay identifier to BlueZ device path. Older files lack this map.
    #[serde(default)]
    devices: BTreeMap<String, String>,
}

/// The file's contents.
#[derive(Serialize, Deserialize)]
struct Kept {
    /// The private key's 32 bytes, in hex.
    private_key: String,
    pairing_id: String,
    #[serde(flatten)]
    phones: Phones,
}

impl LongTermKey {
    /// The key kept at `path`, or a new one, which is then kept there.
    pub fn load_or_create(path: &Path) -> Result<Self, String> {
        if let Some(key) = Self::load(path)? {
            return Ok(key);
        }
        let made = Self::generate(path)?;
        made.keep(&Phones::default())?;
        Ok(made)
    }

    /// Forget can run with CarPlay disabled. Never create a key in that case.
    pub fn load(path: &Path) -> Result<Option<Self>, String> {
        let shown = path.display();
        match fs::read_to_string(path) {
            Ok(text) => {
                let kept: Kept =
                    serde_json::from_str(&text).map_err(|e| format!("{shown}: {e}"))?;
                let private = unhex(&kept.private_key).ok_or(format!("{shown}: no key"))?;
                let key = PKey::private_key_from_raw_bytes(&private, Id::ED25519)
                    .map_err(|e| format!("{shown}: {e}"))?;
                Ok(Some(Self {
                    key,
                    pairing_id: kept.pairing_id,
                    path: path.into(),
                    phones: Mutex::new(kept.phones),
                }))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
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
            phones: Mutex::default(),
        })
    }

    /// Only root reads it.
    fn keep(&self, phones: &Phones) -> Result<(), String> {
        self.write(phones)
            .map_err(|e| format!("{}: {e}", self.path.display()))
    }

    fn write(&self, phones: &Phones) -> std::io::Result<()> {
        let private = self.key.raw_private_key().map_err(std::io::Error::other)?;
        let kept = Kept {
            private_key: hex(&private),
            pairing_id: self.pairing_id.clone(),
            phones: phones.clone(),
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

    /// Serialize changes through the rename, including a concurrent Forget.
    /// Publish the new state only once both maps are safely on disk.
    fn update(
        &self,
        change: impl FnOnce(&mut Phones) -> Result<bool, String>,
    ) -> Result<bool, String> {
        let mut phones = self.phones.lock().unwrap();
        let mut next = phones.clone();
        if !change(&mut next)? {
            return Ok(false);
        }
        self.keep(&next)?;
        *phones = next;
        Ok(true)
    }

    /// Pair-setup supplies a new key for the device that started CarPlay.
    pub fn pair(&self, id: &str, public: &[u8], device: &str) -> Result<(), String> {
        self.update(|phones| {
            if phones.devices.get(id).is_some_and(|owner| owner != device) {
                return Err("CarPlay identifier belongs to another Bluetooth device".into());
            }
            phones.pairings.insert(id.into(), hex(public));
            phones.devices.insert(id.into(), device.into());
            Ok(true)
        })?;
        Ok(())
    }

    /// Only link a legacy record after the phone proves possession of the
    /// same key. A concurrent Forget must never recreate a removed record.
    pub fn verified(&self, id: &str, public: &[u8], device: &str) -> Result<(), String> {
        self.update(|phones| {
            if phones
                .pairings
                .get(id)
                .and_then(|key| unhex(key))
                .as_deref()
                != Some(public)
            {
                return Err("CarPlay pairing changed during verification".into());
            }
            if let Some(owner) = phones.devices.get(id) {
                return if owner == device {
                    Ok(false)
                } else {
                    Err("CarPlay identifier belongs to another Bluetooth device".into())
                };
            }
            phones.devices.insert(id.into(), device.into());
            Ok(true)
        })?;
        Ok(())
    }

    /// A phone can have several identifiers after a reset or re-pairing.
    pub fn forget(&self, device: &str) -> Result<bool, String> {
        self.update(|phones| {
            let before = phones.devices.len();
            phones.devices.retain(|id, owner| {
                if owner == device {
                    phones.pairings.remove(id);
                    return false;
                }
                true
            });
            Ok(phones.devices.len() != before)
        })
    }

    /// The public key of the paired iPhone `id`.
    pub fn paired(&self, id: &str) -> Option<Vec<u8>> {
        unhex(self.phones.lock().unwrap().pairings.get(id)?)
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
