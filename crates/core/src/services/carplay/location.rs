//! The car's position for iPhones: the GNSS receiver's NMEA sentences, as
//! gpsd gives them, kept for the iPhones' iAP2 links. As for Android Auto, an
//! iPhone is offered the position only if a receiver is connected when it
//! connects. Each link sends its iPhone the types it asked for
//! (StartLocationInformation), one LocationInformation per sentence, until it
//! stops them. The sentences keep the receiver's own time, which the Pi's
//! clock, without a battery, may not have.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crate::services::gnss::GnssUpdate;

/// The types identification offers: fix data and the recommended minimum.
pub const TYPES: [&str; 2] = ["GGA", "RMC"];

/// Sentences kept for a link that has not taken them yet: gpsd gives a few
/// each second, and a link looks every 20 ms.
const KEPT: usize = 32;

/// The latest sentences, shared by the GNSS service and the iAP2 links.
#[derive(Clone, Debug, Default)]
pub struct Location(Arc<Mutex<Sentences>>);

#[derive(Debug, Default)]
struct Sentences {
    /// Whether gpsd reports a receiver.
    receiver: bool,
    /// The number of the latest sentence; 0, none yet.
    latest: u64,
    kept: VecDeque<(u64, String)>,
}

impl Location {
    /// Takes the GNSS service's updates: whether a receiver is connected, and
    /// its sentences.
    pub fn update(&self, update: &GnssUpdate) {
        match update {
            GnssUpdate::Receiver(connected) => self.0.lock().unwrap().receiver = *connected,
            GnssUpdate::Nmea(sentence) => self.push(sentence),
            GnssUpdate::Fix(_) => {}
        }
    }

    /// Whether a receiver is connected: an iPhone connecting now is offered
    /// the position.
    pub fn receiver(&self) -> bool {
        self.0.lock().unwrap().receiver
    }

    /// Keeps `sentence` if it is one of [`TYPES`].
    pub fn push(&self, sentence: &str) {
        let sentence = sentence.trim();
        if kind(sentence).is_none() {
            return;
        }
        let mut sentences = self.0.lock().unwrap();
        sentences.latest += 1;
        let number = sentences.latest;
        sentences.kept.push_back((number, sentence.into()));
        if sentences.kept.len() > KEPT {
            sentences.kept.pop_front();
        }
    }

    /// The number of the latest sentence: a link that starts from it gets
    /// only those that come later.
    pub fn latest(&self) -> u64 {
        self.0.lock().unwrap().latest
    }

    /// The sentences that came after `seen`, oldest first, and the latest's
    /// number.
    pub fn since(&self, seen: u64) -> (Vec<String>, u64) {
        let sentences = self.0.lock().unwrap();
        let new = sentences
            .kept
            .iter()
            .filter(|(number, _)| *number > seen)
            .map(|(_, sentence)| sentence.clone())
            .collect();
        (new, sentences.latest)
    }
}

/// A sentence's type among [`TYPES`], whatever its talker: $GPGGA and $GNGGA
/// are both GGA.
pub fn kind(sentence: &str) -> Option<&'static str> {
    let kind = sentence.strip_prefix('$')?.get(2..5)?;
    TYPES.into_iter().find(|known| *known == kind)
}
