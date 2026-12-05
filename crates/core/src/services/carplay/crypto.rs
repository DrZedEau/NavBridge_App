//! The cryptography of CarPlay's pairing, its encrypted channels and
//! auth-setup, on OpenSSL: SHA-1, SHA-256, SHA-512, HKDF-SHA512, AES-128-CTR,
//! ChaCha20-Poly1305, X25519 and Ed25519 signatures.

use openssl::derive::Deriver;
use openssl::hash::MessageDigest;
use openssl::pkey::{Id, PKey, Private};
use openssl::sha::{Sha1, Sha256, Sha512};
use openssl::sign::{Signer, Verifier};
use openssl::symm::{self, decrypt_aead, encrypt_aead, Cipher};

/// ChaCha20-Poly1305's tag, after each sealed message.
pub const TAG: usize = 16;

/// SHA-512 of the parts, one after another.
pub fn sha512(parts: &[&[u8]]) -> [u8; 64] {
    let mut hash = Sha512::new();
    for part in parts {
        hash.update(part);
    }
    hash.finish()
}

/// SHA-256 of the parts, one after another.
pub fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update(part);
    }
    hash.finish()
}

/// SHA-1 of the parts, one after another.
pub fn sha1(parts: &[&[u8]]) -> [u8; 20] {
    let mut hash = Sha1::new();
    for part in parts {
        hash.update(part);
    }
    hash.finish()
}

/// AES-128 in counter mode, from `iv`: the same call encrypts and decrypts.
pub fn aes_128_ctr(key: &[u8; 16], iv: &[u8; 16], data: &[u8]) -> Result<Vec<u8>, String> {
    symm::encrypt(Cipher::aes_128_ctr(), key, Some(iv), data).map_err(|e| e.to_string())
}

fn hmac_sha512(key: &[u8], data: &[u8]) -> Result<Vec<u8>, String> {
    let key = PKey::hmac(key).map_err(|e| e.to_string())?;
    let mut signer = Signer::new(MessageDigest::sha512(), &key).map_err(|e| e.to_string())?;
    signer.update(data).map_err(|e| e.to_string())?;
    signer.sign_to_vec().map_err(|e| e.to_string())
}

/// A 32-byte key from `secret` (RFC 5869, with SHA-512), as pairing names
/// them: a salt and an info string.
pub fn hkdf_sha512(secret: &[u8], salt: &str, info: &str) -> Result<[u8; 32], String> {
    let pseudorandom = hmac_sha512(salt.as_bytes(), secret)?;
    let mut block = info.as_bytes().to_vec();
    block.push(1);
    let output = hmac_sha512(&pseudorandom, &block)?;
    let mut key = [0u8; 32];
    key.copy_from_slice(&output[..32]);
    Ok(key)
}

/// A pairing message's nonce: four zero bytes, then its eight-letter label,
/// as PS-Msg05.
pub fn label_nonce(label: &str) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    let label = label.as_bytes();
    let length = label.len().min(8);
    nonce[4..4 + length].copy_from_slice(&label[..length]);
    nonce
}

/// An encrypted frame's nonce: four zero bytes, then the frame's number,
/// little-endian.
pub fn counter_nonce(counter: u64) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[4..].copy_from_slice(&counter.to_le_bytes());
    nonce
}

/// `plain` encrypted, followed by its tag.
pub fn seal(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], plain: &[u8]) -> Result<Vec<u8>, String> {
    let mut tag = [0u8; TAG];
    let cipher = Cipher::chacha20_poly1305();
    let mut sealed =
        encrypt_aead(cipher, key, Some(nonce), aad, plain, &mut tag).map_err(|e| e.to_string())?;
    sealed.extend_from_slice(&tag);
    Ok(sealed)
}

/// What `seal` sealed, if its tag holds.
pub fn open(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    sealed: &[u8],
) -> Result<Vec<u8>, String> {
    let Some(at) = sealed.len().checked_sub(TAG) else {
        return Err("shorter than its tag".into());
    };
    let (data, tag) = sealed.split_at(at);
    decrypt_aead(
        Cipher::chacha20_poly1305(),
        key,
        Some(nonce),
        aad,
        data,
        tag,
    )
    .map_err(|_| "does not authenticate".to_string())
}

/// A one-off X25519 key pair, for pair-verify.
pub struct Ephemeral(PKey<Private>);

impl Ephemeral {
    pub fn generate() -> Result<Self, String> {
        PKey::generate_x25519().map(Self).map_err(|e| e.to_string())
    }

    pub fn public(&self) -> Vec<u8> {
        self.0.raw_public_key().unwrap_or_default()
    }

    /// The secret shared with the holder of `peer`'s private key.
    pub fn shared(&self, peer: &[u8]) -> Result<Vec<u8>, String> {
        let peer = PKey::public_key_from_raw_bytes(peer, Id::X25519).map_err(|e| e.to_string())?;
        let mut deriver = Deriver::new(&self.0).map_err(|e| e.to_string())?;
        deriver.set_peer(&peer).map_err(|e| e.to_string())?;
        let shared = deriver.derive_to_vec().map_err(|e| e.to_string())?;
        if shared.iter().all(|byte| *byte == 0) {
            return Err("a shared secret of zeros".into());
        }
        Ok(shared)
    }
}

/// Whether `signature` is `public`'s Ed25519 signature of `message`.
pub fn verify_ed25519(public: &[u8], message: &[u8], signature: &[u8]) -> bool {
    let Ok(public) = PKey::public_key_from_raw_bytes(public, Id::ED25519) else {
        return false;
    };
    Verifier::new_without_digest(&public)
        .and_then(|mut verifier| verifier.verify_oneshot(signature, message))
        .unwrap_or(false)
}

/// An Ed25519 signature of `message` with `key`.
pub fn sign_ed25519(key: &PKey<Private>, message: &[u8]) -> Result<Vec<u8>, String> {
    Signer::new_without_digest(key)
        .and_then(|mut signer| signer.sign_oneshot_to_vec(message))
        .map_err(|e| e.to_string())
}
