//! The car's position for iPhones: the GNSS receiver's NMEA sentences, as
//! gpsd gives them, and the I-Bus's speed, kept for the iPhones' iAP2 links.
//! As for Android Auto, an iPhone is offered the receiver's sentences if a
//! receiver is connected when it connects, and the speed if the I-Bus is read
//! then; it gets the I-Bus's speed while no fix under 2 seconds old carries a
//! speed. Each link sends its iPhone the types it asked for
//! (StartLocationInformation), one LocationInformation per sentence, until it
//! stops them. The receiver's sentences keep its own time, which the Pi's
//! clock, without a battery, may not have.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use navbridge_common::VehicleSnapshot;

use crate::services::gnss::GnssUpdate;

/// The types identification offers: the receiver's fix data and recommended
/// minimum, and the car's speed.
pub const TYPES: [&str; 3] = ["GGA", "RMC", VEHICLE_SPEED];

/// Apple's sentence for the car's speed.
pub const VEHICLE_SPEED: &str = "PASCD";

/// How old the latest fix may be for its speed to stand for the car's: older,
/// or without a speed, the I-Bus's goes instead. As Android Auto's.
const FRESH_FIX: Duration = Duration::from_secs(2);

/// What identification offers of the car's position, as the car can give it
/// when the iPhone connects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Offer {
    /// The receiver's sentences: a receiver is connected.
    pub fixes: bool,
    /// The car's speed: the I-Bus is read.
    pub speed: bool,
}

impl Offer {
    pub fn any(self) -> bool {
        self.fixes || self.speed
    }
}

/// Sentences kept for a link that has not taken them yet: gpsd gives a few
/// each second, and a link looks every 20 ms.
const KEPT: usize = 32;

/// The latest sentences, shared by the GNSS service and the iAP2 links.
#[derive(Clone, Debug, Default)]
pub struct Location(Arc<Mutex<Sentences>>);

#[derive(Debug)]
struct Sentences {
    /// Whether gpsd reports a receiver.
    receiver: bool,
    /// Whether the I-Bus is read.
    speedometer: bool,
    /// When the latest fix with a speed came.
    gnss_speed: Option<Instant>,
    /// Where the speed sentences' times count from.
    epoch: Instant,
    /// The number of the latest sentence; 0, none yet.
    latest: u64,
    kept: VecDeque<(u64, String)>,
}

impl Default for Sentences {
    fn default() -> Self {
        Self {
            receiver: false,
            speedometer: false,
            gnss_speed: None,
            epoch: Instant::now(),
            latest: 0,
            kept: VecDeque::new(),
        }
    }
}

impl Location {
    /// Takes the GNSS service's updates: whether a receiver is connected, its
    /// sentences, and whether its fixes carry a speed.
    pub fn update(&self, update: &GnssUpdate) {
        self.update_at(update, Instant::now());
    }

    pub(super) fn update_at(&self, update: &GnssUpdate, now: Instant) {
        match update {
            GnssUpdate::Receiver(connected) => self.0.lock().unwrap().receiver = *connected,
            GnssUpdate::Nmea(sentence) => self.push(sentence),
            GnssUpdate::Fix(fix) => {
                if fix.speed.is_some() {
                    self.0.lock().unwrap().gnss_speed = Some(now);
                }
            }
        }
    }

    /// Takes the car's I-Bus, at each snapshot (twice a second, and at each
    /// change): whether it is read, and its speed, which becomes a speed
    /// sentence while no fresh fix carries one.
    pub fn set_vehicle(&self, vehicle: &VehicleSnapshot) {
        self.set_vehicle_at(vehicle, Instant::now());
    }

    pub(super) fn set_vehicle_at(&self, vehicle: &VehicleSnapshot, now: Instant) {
        let sentence = {
            let mut sentences = self.0.lock().unwrap();
            sentences.speedometer = vehicle.interface;
            let fresh = sentences
                .gnss_speed
                .is_some_and(|at| now.saturating_duration_since(at) < FRESH_FIX);
            match vehicle.speed_kmh {
                Some(kmh) if vehicle.interface && !fresh => {
                    let seconds = now.saturating_duration_since(sentences.epoch);
                    // The I-Bus tells reverse from the other gears only.
                    let gear = if vehicle.reverse == Some(true) {
                        'R'
                    } else {
                        'D'
                    };
                    Some(vehicle_speed(
                        seconds.as_secs_f64(),
                        gear,
                        &[(0.0, f64::from(kmh) / 3.6)],
                    ))
                }
                _ => None,
            }
        };
        if let Some(sentence) = sentence {
            self.push(&sentence);
        }
    }

    /// What an iPhone connecting now is offered.
    pub fn offer(&self) -> Offer {
        let sentences = self.0.lock().unwrap();
        Offer {
            fixes: sentences.receiver,
            speed: sentences.speedometer,
        }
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
/// are both GGA. A proprietary sentence ($P...) is its whole address.
pub fn kind(sentence: &str) -> Option<&'static str> {
    let address = sentence.strip_prefix('$')?.split([',', '*']).next()?;
    let kind = if address.starts_with('P') {
        address
    } else {
        address.get(2..)?
    };
    TYPES.into_iter().find(|known| *known == kind)
}

/// Apple's sentence for the car's speed, as a CarPlay head unit sends it
/// (DiPlay-MG4 copied it from one): the first sample's time in seconds, `C`,
/// the gear (P, R, N or D), `0`, the number of samples, then each sample's
/// offset from that time in seconds and its speed in m/s.
pub fn vehicle_speed(seconds: f64, gear: char, samples: &[(f64, f64)]) -> String {
    let mut body = format!("{VEHICLE_SPEED},{seconds:.3},C,{gear},0,{}", samples.len());
    for (offset, mps) in samples {
        body += &format!(",{offset:.2},{:.3}", mps.max(0.0));
    }
    let checksum = body.bytes().fold(0u8, |sum, byte| sum ^ byte);
    format!("${body}*{checksum:02X}")
}
