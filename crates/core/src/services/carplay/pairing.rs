//! CarPlay's pairing at the receiver, without I/O. Pair-setup: SRP with the
//! setup code proves both sides, then each gives the other its long-term
//! public key, signed, and the car keeps the iPhone's. Pair-verify, on each
//! connection: an X25519 exchange signed with the long-term keys, which gives
//! the encrypted channel's keys. Their messages are TLV8: a type byte, a
//! length byte and the value; a value longer than 255 bytes is cut into
//! items of the same type, each but the last 255 bytes long.

use super::crypto::{self, Ephemeral};
use super::keys::LongTermKey;
use super::srp::SrpServer;

// TLV types.
pub const METHOD: u8 = 0x00;
pub const IDENTIFIER: u8 = 0x01;
pub const SALT: u8 = 0x02;
pub const PUBLIC_KEY: u8 = 0x03;
pub const PROOF: u8 = 0x04;
pub const ENCRYPTED_DATA: u8 = 0x05;
pub const STATE: u8 = 0x06;
pub const ERROR: u8 = 0x07;
pub const SIGNATURE: u8 = 0x0A;

/// The error a refused step answers with.
pub const ERROR_AUTHENTICATION: u8 = 0x02;

pub const SETUP_USERNAME: &str = "Pair-Setup";
/// The setup code of CarPlay's pair-setup: nobody types it.
pub const SETUP_CODE: &str = "3939";

pub type Items = Vec<(u8, Vec<u8>)>;

pub fn encode(items: &[(u8, &[u8])]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (kind, value) in items {
        if value.is_empty() {
            bytes.extend([*kind, 0]);
        }
        for piece in value.chunks(255) {
            bytes.extend([*kind, piece.len() as u8]);
            bytes.extend_from_slice(piece);
        }
    }
    bytes
}

pub fn decode(bytes: &[u8]) -> Result<Items, String> {
    let mut items: Items = Vec::new();
    let (mut at, mut continued) = (0, false);
    while at < bytes.len() {
        let (kind, length) = match bytes.get(at..at + 2) {
            Some(&[kind, length]) => (kind, usize::from(length)),
            _ => return Err("a TLV cut short".into()),
        };
        let value = bytes
            .get(at + 2..at + 2 + length)
            .ok_or("a TLV cut short")?;
        match items.last_mut() {
            Some((last, data)) if continued && *last == kind => data.extend_from_slice(value),
            _ => items.push((kind, value.to_vec())),
        }
        continued = length == 255;
        at += 2 + length;
    }
    Ok(items)
}

pub fn find(items: &Items, kind: u8) -> Option<&[u8]> {
    items
        .iter()
        .find(|(item, _)| *item == kind)
        .map(|(_, value)| value.as_slice())
}

fn state(items: &Items) -> u8 {
    find(items, STATE)
        .and_then(|state| state.first().copied())
        .unwrap_or(0)
}

/// The answer to a refused step.
fn refusal(state: u8) -> Vec<u8> {
    encode(&[(STATE, &[state]), (ERROR, &[ERROR_AUTHENTICATION])])
}

/// The encrypted channel's keys, from pair-verify.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelKeys {
    /// For what the iPhone sends.
    pub read: [u8; 32],
    /// For what the car sends.
    pub write: [u8; 32],
    /// The X25519 secret they come from, as the session's other channels'
    /// keys do.
    pub shared: Vec<u8>,
}

/// What a pairing message did, for the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Progress {
    /// A step answered, with this state.
    Step(u8),
    /// Pair-setup is done: the iPhone, by its pairing identifier, is kept.
    Paired(String),
    /// Pair-verify is done: the channel is to be encrypted.
    Verified { iphone: String, keys: ChannelKeys },
    /// A step refused, and why.
    Refused(String),
}

type Answer = Result<(Vec<u8>, Progress), String>;

/// One connection's pair-setup.
#[derive(Default)]
pub struct PairSetup {
    srp: Option<SrpServer>,
    /// SRP's session key, once the iPhone's proof matched.
    session: Option<Vec<u8>>,
}

impl PairSetup {
    /// The answer to the iPhone's message `body`.
    pub fn handle(&mut self, body: &[u8], car: &LongTermKey, device: &str) -> (Vec<u8>, Progress) {
        let items = match decode(body) {
            Ok(items) => items,
            Err(e) => return (refusal(0), Progress::Refused(e)),
        };
        let state = state(&items);
        let answer = match state {
            1 => self.start(),
            3 => self.prove(&items),
            5 => self.exchange(&items, car, device),
            _ => Err(format!("pair-setup has no step {state}")),
        };
        answer.unwrap_or_else(|e| {
            *self = Self::default();
            (refusal(state.saturating_add(1)), Progress::Refused(e))
        })
    }

    /// M1 to M2: the salt and the car's SRP public key.
    fn start(&mut self) -> Answer {
        let srp = SrpServer::new(SETUP_USERNAME, SETUP_CODE)?;
        let answer = encode(&[
            (STATE, &[2]),
            (PUBLIC_KEY, srp.public_key()),
            (SALT, srp.salt()),
        ]);
        *self = Self {
            srp: Some(srp),
            session: None,
        };
        Ok((answer, Progress::Step(2)))
    }

    /// M3 to M4: the iPhone's proof checked, and the car's.
    fn prove(&mut self, items: &Items) -> Answer {
        let srp = self
            .srp
            .as_ref()
            .ok_or("pair-setup's step 3 before step 1")?;
        let client = find(items, PUBLIC_KEY).ok_or("no SRP public key")?;
        let proof = find(items, PROOF).ok_or("no SRP proof")?;
        let (session, answer) = srp.verify(client, proof)?;
        self.session = Some(session);
        Ok((
            encode(&[(STATE, &[4]), (PROOF, &answer)]),
            Progress::Step(4),
        ))
    }

    /// M5 to M6: the iPhone's long-term key, signed, for the car's.
    fn exchange(&mut self, items: &Items, car: &LongTermKey, device: &str) -> Answer {
        let session = self
            .session
            .as_ref()
            .ok_or("pair-setup's step 5 before the proofs")?;
        let sealed = find(items, ENCRYPTED_DATA).ok_or("no encrypted data")?;
        let key = crypto::hkdf_sha512(
            session,
            "Pair-Setup-Encrypt-Salt",
            "Pair-Setup-Encrypt-Info",
        )?;
        let inner = crypto::open(&key, &crypto::label_nonce("PS-Msg05"), &[], sealed)
            .map_err(|e| format!("pair-setup's step 5 {e}"))?;
        let inner = decode(&inner)?;
        let id = find(&inner, IDENTIFIER).ok_or("no iPhone identifier")?;
        let public = find(&inner, PUBLIC_KEY).ok_or("no iPhone public key")?;
        let signature = find(&inner, SIGNATURE).ok_or("no iPhone signature")?;
        let signed = crypto::hkdf_sha512(
            session,
            "Pair-Setup-Controller-Sign-Salt",
            "Pair-Setup-Controller-Sign-Info",
        )?;
        if !crypto::verify_ed25519(public, &[&signed[..], id, public].concat(), signature) {
            return Err("the iPhone's signature does not hold".into());
        }
        let iphone = String::from_utf8_lossy(id).into_owned();

        let signed = crypto::hkdf_sha512(
            session,
            "Pair-Setup-Accessory-Sign-Salt",
            "Pair-Setup-Accessory-Sign-Info",
        )?;
        let (car_id, car_public) = (car.pairing_id.as_bytes(), car.public());
        let signature = car.sign(&[&signed[..], car_id, &car_public].concat())?;
        let inner = encode(&[
            (IDENTIFIER, car_id),
            (PUBLIC_KEY, &car_public),
            (SIGNATURE, &signature),
        ]);
        let sealed = crypto::seal(&key, &crypto::label_nonce("PS-Msg06"), &[], &inner)?;
        car.pair(&iphone, public, device)?;
        *self = Self::default();
        Ok((
            encode(&[(STATE, &[6]), (ENCRYPTED_DATA, &sealed)]),
            Progress::Paired(iphone),
        ))
    }
}

/// One connection's pair-verify.
#[derive(Default)]
pub struct PairVerify {
    pending: Option<Verifying>,
}

struct Verifying {
    /// The iPhone's ephemeral public key, and the car's.
    client: Vec<u8>,
    ours: Vec<u8>,
    shared: Vec<u8>,
    key: [u8; 32],
}

impl PairVerify {
    /// The answer to the iPhone's message `body`.
    pub fn handle(&mut self, body: &[u8], car: &LongTermKey, device: &str) -> (Vec<u8>, Progress) {
        let items = match decode(body) {
            Ok(items) => items,
            Err(e) => return (refusal(0), Progress::Refused(e)),
        };
        let state = state(&items);
        let answer = match state {
            1 => self.start(&items, car),
            3 => self.finish(&items, car, device),
            _ => Err(format!("pair-verify has no step {state}")),
        };
        answer.unwrap_or_else(|e| {
            self.pending = None;
            (refusal(state.saturating_add(1)), Progress::Refused(e))
        })
    }

    /// M1 to M2: the car's ephemeral key, and its signature.
    fn start(&mut self, items: &Items, car: &LongTermKey) -> Answer {
        let client = find(items, PUBLIC_KEY).ok_or("no ephemeral public key")?;
        let ephemeral = Ephemeral::generate()?;
        let shared = ephemeral.shared(client)?;
        let ours = ephemeral.public();
        let car_id = car.pairing_id.as_bytes();
        let signature = car.sign(&[&ours[..], car_id, client].concat())?;
        let key = crypto::hkdf_sha512(
            &shared,
            "Pair-Verify-Encrypt-Salt",
            "Pair-Verify-Encrypt-Info",
        )?;
        let inner = encode(&[(IDENTIFIER, car_id), (SIGNATURE, &signature)]);
        let sealed = crypto::seal(&key, &crypto::label_nonce("PV-Msg02"), &[], &inner)?;
        let answer = encode(&[
            (STATE, &[2]),
            (PUBLIC_KEY, &ours),
            (ENCRYPTED_DATA, &sealed),
        ]);
        self.pending = Some(Verifying {
            client: client.to_vec(),
            ours,
            shared,
            key,
        });
        Ok((answer, Progress::Step(2)))
    }

    /// M3 to M4: the iPhone's signature, with the key it paired with.
    fn finish(&mut self, items: &Items, car: &LongTermKey, device: &str) -> Answer {
        let pending = self
            .pending
            .take()
            .ok_or("pair-verify's step 3 before step 1")?;
        let sealed = find(items, ENCRYPTED_DATA).ok_or("no encrypted data")?;
        let inner = crypto::open(&pending.key, &crypto::label_nonce("PV-Msg03"), &[], sealed)
            .map_err(|e| format!("pair-verify's step 3 {e}"))?;
        let inner = decode(&inner)?;
        let id = find(&inner, IDENTIFIER).ok_or("no iPhone identifier")?;
        let signature = find(&inner, SIGNATURE).ok_or("no iPhone signature")?;
        let iphone = String::from_utf8_lossy(id).into_owned();
        let public = car
            .paired(&iphone)
            .ok_or_else(|| format!("the iPhone {iphone} is not paired"))?;
        let signed = [&pending.client[..], id, &pending.ours].concat();
        if !crypto::verify_ed25519(&public, &signed, signature) {
            return Err("the iPhone's signature does not hold".into());
        }
        car.verified(&iphone, &public, device)?;
        // Crossed: the car reads what the iPhone writes.
        let shared = &pending.shared;
        let keys = ChannelKeys {
            read: crypto::hkdf_sha512(shared, "Control-Salt", "Control-Write-Encryption-Key")?,
            write: crypto::hkdf_sha512(shared, "Control-Salt", "Control-Read-Encryption-Key")?,
            shared: shared.clone(),
        };
        Ok((
            encode(&[(STATE, &[4])]),
            Progress::Verified { iphone, keys },
        ))
    }
}
