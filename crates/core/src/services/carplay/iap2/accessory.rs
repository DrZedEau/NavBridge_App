//! The accessory's side of the control session for wireless CarPlay: it
//! proves itself with the MFi coprocessor, identifies itself, gives the iPhone
//! the hotspot's network when asked, and, once the iPhone says wireless
//! CarPlay is available, starts the session: CarPlayStartSession tells it
//! where the car's CarPlay receiver is on the hotspot. An iPhone whose
//! session has ended, refused or lost, says so again on the same link: it is
//! started again, once no session runs at the receiver. Display changes can
//! also request a fresh start on the existing link. Once the iPhone asks
//! for the car's position, each NMEA sentence of the types it asked for goes
//! as LocationInformation. It does no I/O: each message from the iPhone gives
//! the reply to send, if any, and a note for the log. The messages that come
//! later are only noted, to learn what the iPhone asks.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::authentication::{answer, Step};
use super::control::*;
use super::identification::{self, Identity};
use crate::services::carplay::location;
use crate::services::carplay::mfi::{Coprocessor, Registers};

// AccessoryWiFiConfigurationInformation's parameters.
const WIFI_SSID: u16 = 1;
const WIFI_PASSPHRASE: u16 = 2;
const WIFI_SECURITY_TYPE: u16 = 3;
const WIFI_CHANNEL: u16 = 4;

/// WPA2 personal, which NetworkManager's hotspot uses.
const SECURITY_WPA2_PERSONAL: u8 = 2;

// CarPlayAvailability's parameters: the wired and wireless transports, each
// a group saying whether CarPlay is available over it.
const AVAILABILITY_WIRELESS: u16 = 1;
const TRANSPORT_AVAILABLE: u16 = 0;

// CarPlayStartSession's parameters.
const START_WIRELESS_ATTRIBUTES: u16 = 1;
const START_PORT: u16 = 2;
const START_DEVICE_IDENTIFIER: u16 = 3;
const START_PUBLIC_KEY: u16 = 4;
const START_SOURCE_VERSION: u16 = 5;
const START_SUPPORTS_MUTUAL_AUTHENTICATION: u16 = 8;

// StartLocationInformation's parameters: the sentence types asked for.
const LOCATION_FIX_DATA: u16 = 1;
const LOCATION_RECOMMENDED_MINIMUM: u16 = 2;
const LOCATION_VEHICLE_SPEED: u16 = 4;
// LocationInformation's parameter.
const LOCATION_NMEA_SENTENCE: u16 = 0;

/// The coprocessor version that can also prove the car to the iPhone in
/// pairing, which CarPlayStartSession would then say.
const MUTUAL_AUTHENTICATION_PROTOCOL: u8 = 3;
/// Whether CarPlayStartSession offers that mutual authentication: not yet.
/// Offered, the iPhone asks for it (MFi4) at the receiver's auth-setup,
/// which takes only the classic authentication, and the session ends there.
const OFFERS_MUTUAL_AUTHENTICATION: bool = false;

// Its wireless attributes. The security type is left out for WPA2: it names
// only WPA3's kinds.
const SESSION_WIFI_SSID: u16 = 0;
const SESSION_WIFI_PASSPHRASE: u16 = 1;
const SESSION_WIFI_CHANNEL: u16 = 2;
const SESSION_IP_ADDRESS: u16 = 3;

/// The network an iPhone joins for wireless CarPlay: the hotspot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WifiConfiguration {
    pub ssid: String,
    pub passphrase: String,
    pub channel: u8,
}

pub fn wifi_configuration(wifi: &WifiConfiguration) -> Message {
    Message::new(
        ACCESSORY_WIFI_CONFIGURATION_INFORMATION,
        vec![
            Parameter::string(WIFI_SSID, &wifi.ssid),
            Parameter::string(WIFI_PASSPHRASE, &wifi.passphrase),
            Parameter::u8(WIFI_SECURITY_TYPE, SECURITY_WPA2_PERSONAL),
            Parameter::u8(WIFI_CHANNEL, wifi.channel),
        ],
    )
}

/// Where the iPhone finds the car's CarPlay receiver once on the hotspot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartSession {
    pub network: WifiConfiguration,
    /// The car's address on the hotspot: IPv6 link-local, as fe80::1.
    pub address: String,
    /// The receiver's TCP port.
    pub port: u16,
    /// The hotspot's MAC address, as 88:A2:9E:53:85:17: the car's identifier
    /// on Wi-Fi.
    pub device_id: String,
    /// The car's long-term public key, in hex, which pairing proves.
    pub public_key: String,
    /// The receiver's version.
    pub source_version: String,
}

/// CarPlayStartSession; `mutual` says the coprocessor can also prove the
/// car in pairing.
pub fn carplay_start_session(start: &StartSession, mutual: bool) -> Message {
    let network = &start.network;
    let mut message = Message::new(
        CARPLAY_START_SESSION,
        vec![
            Parameter::group(
                START_WIRELESS_ATTRIBUTES,
                &[
                    Parameter::string(SESSION_WIFI_SSID, &network.ssid),
                    Parameter::string(SESSION_WIFI_PASSPHRASE, &network.passphrase),
                    Parameter::u8(SESSION_WIFI_CHANNEL, network.channel),
                    // A list of addresses, each ending in NUL: here one.
                    Parameter::string(SESSION_IP_ADDRESS, &start.address),
                ],
            ),
            Parameter::u32(START_PORT, u32::from(start.port)),
            Parameter::string(START_DEVICE_IDENTIFIER, &start.device_id),
            Parameter::string(START_PUBLIC_KEY, &start.public_key),
            Parameter::string(START_SOURCE_VERSION, &start.source_version),
        ],
    );
    if mutual {
        let parameter = Parameter::u8(START_SUPPORTS_MUTUAL_AUTHENTICATION, 1);
        message.parameters.push(parameter);
    }
    message
}

/// Whether CarPlayAvailability says wireless CarPlay is available.
fn wireless_available(message: &Message) -> bool {
    message
        .parameter(AVAILABILITY_WIRELESS)
        .and_then(|wireless| wireless.members().ok())
        .is_some_and(|members| {
            members
                .iter()
                .any(|member| member.id == TRANSPORT_AVAILABLE && member.data == [1])
        })
}

/// A one-shot request shared only by the receiver and the iAP2 controller
/// that started this projection. No queue survives a Bluetooth reconnect.
#[derive(Clone, Default)]
pub struct Restart(Arc<AtomicBool>);

impl Restart {
    pub fn request(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn pending(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    pub fn cancel(&self) {
        self.0.store(false, Ordering::Release);
    }

    fn take(&self) -> bool {
        self.0.swap(false, Ordering::AcqRel)
    }
}

/// Give the iPhone time to tear down its old display before asking it to
/// negotiate the new settings. Keep servicing iAP2 throughout the pause.
const DISPLAY_SETTLE: Duration = Duration::from_secs(2);

/// Allow time for the Wi-Fi connection to arrive after an unsolicited start.
/// Only a fresh availability message from the phone can trigger a retry.
const START_GRACE: Duration = Duration::from_secs(2);

/// What the controller asks of the hotspot.
pub trait Hotspot {
    /// Its network, once it is up.
    fn network(&self) -> Result<WifiConfiguration, String>;
    /// Where the car's CarPlay receiver is on it, once it listens.
    fn session(&self, restart: &Restart) -> Result<StartSession, String>;
    /// Whether a receiver connection or the previous screen is still active.
    fn busy(&self) -> bool;
    /// An Android phone took the projection since the link opened, and has
    /// it: the iPhone's session waits.
    fn held(&self) -> bool;
}

/// What a message from the iPhone did, for the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Note {
    CertificateSent,
    ChallengeSigned,
    Authenticated,
    AuthenticationFailed,
    IdentificationSent,
    Identified,
    /// The parameters the iPhone refused.
    IdentificationRejected(Vec<String>),
    /// The iPhone refused the location: identification went again without
    /// it.
    IdentificationResent(Vec<String>),
    /// The iPhone asks for these sentence types, as GGA; none, none of
    /// those the car offers.
    LocationStarted(Vec<&'static str>),
    LocationStopped,
    WifiSent {
        ssid: String,
        channel: u8,
    },
    WifiUnavailable(String),
    /// CarPlayStartSession went to the iPhone; `again`, after a session
    /// that ended.
    SessionStarted {
        address: String,
        port: u16,
        again: bool,
        display_change: bool,
    },
    /// Wireless CarPlay is available, but the receiver is not.
    SessionUnavailable(String),
    /// Wireless CarPlay is available again while a session still runs at the
    /// receiver: it starts once that ends.
    SessionWaits,
    /// A phone's availability crossed our own start on the same link.
    SessionStarting,
    /// Wireless CarPlay is available while an Android phone that took the
    /// projection has it: the session starts once it leaves.
    SessionHeld,
    /// Anything else, described.
    Other(String),
}

pub struct Controller<R> {
    coprocessor: Coprocessor<R>,
    identity: Identity,
    /// The Bluetooth adapter's address, as written.
    bluetooth: [u8; 6],
    /// How many times CarPlayStartSession went on this link.
    starts: u32,
    restart: Restart,
    /// Starts counting only once both the receiver and the view are idle.
    restart_ready_at: Option<Instant>,
    /// Coalesce an availability notification that crosses a display restart.
    /// A later request still works if the phone ignored our first start.
    restarting_until: Option<Instant>,
    /// The iPhone said wireless CarPlay is available while a session still
    /// ran at the receiver: it starts once that has ended.
    waiting: bool,
    /// What identification offers of the location: given at the start, as
    /// the car can give it then; nothing once the iPhone refused it.
    offer: location::Offer,
    /// The sentence types the iPhone asked for, while it wants them.
    location: Vec<&'static str>,
}

impl<R: Registers> Controller<R> {
    /// Identification offers the car's position as `offer` says.
    pub fn new(
        coprocessor: Coprocessor<R>,
        identity: Identity,
        bluetooth: [u8; 6],
        offer: location::Offer,
    ) -> Self {
        Self {
            coprocessor,
            identity,
            bluetooth,
            starts: 0,
            restart: Restart::default(),
            restart_ready_at: None,
            restarting_until: None,
            waiting: false,
            offer,
            location: Vec::new(),
        }
    }

    /// Whether the iPhone wants the car's position now.
    pub fn wants_location(&self) -> bool {
        !self.location.is_empty()
    }

    /// LocationInformation with `sentence`, if the iPhone asked for its type.
    pub fn location(&self, sentence: &str) -> Option<Message> {
        let kind = location::kind(sentence)?;
        self.location.contains(&kind).then(|| {
            Message::new(
                LOCATION_INFORMATION,
                vec![Parameter::string(LOCATION_NMEA_SENTENCE, sentence)],
            )
        })
    }

    /// The reply to `message`, if any, and what it did. `hotspot` gives the
    /// network and the receiver when the iPhone needs them. An error is the
    /// coprocessor's, and ends the link.
    pub fn handle(
        &mut self,
        message: &Message,
        hotspot: &impl Hotspot,
    ) -> io::Result<(Option<Message>, Note)> {
        if let Some(step) = answer(&mut self.coprocessor, message)? {
            return Ok(match step {
                Step::Reply(reply) => {
                    let note = if reply.id == AUTHENTICATION_CERTIFICATE {
                        Note::CertificateSent
                    } else {
                        Note::ChallengeSigned
                    };
                    (Some(reply), note)
                }
                Step::Succeeded => (None, Note::Authenticated),
                Step::Failed => (None, Note::AuthenticationFailed),
            });
        }
        Ok(match message.id {
            START_IDENTIFICATION => (
                Some(identification::information(
                    &self.identity,
                    self.bluetooth,
                    self.offer,
                )),
                Note::IdentificationSent,
            ),
            IDENTIFICATION_ACCEPTED => (None, Note::Identified),
            // As LIVI does: without the location, which the car can do
            // without, rather than no CarPlay.
            IDENTIFICATION_REJECTED
                if self.offer.any() && identification::refuses_location(message) =>
            {
                self.offer = location::Offer::default();
                (
                    Some(identification::information(
                        &self.identity,
                        self.bluetooth,
                        self.offer,
                    )),
                    Note::IdentificationResent(identification::rejected(message)),
                )
            }
            IDENTIFICATION_REJECTED => (
                None,
                Note::IdentificationRejected(identification::rejected(message)),
            ),
            START_LOCATION_INFORMATION => {
                self.location = [
                    (LOCATION_FIX_DATA, "GGA"),
                    (LOCATION_RECOMMENDED_MINIMUM, "RMC"),
                    (LOCATION_VEHICLE_SPEED, location::VEHICLE_SPEED),
                ]
                .into_iter()
                .filter(|(asked, _)| message.parameter(*asked).is_some())
                .map(|(_, kind)| kind)
                .collect();
                (None, Note::LocationStarted(self.location.clone()))
            }
            STOP_LOCATION_INFORMATION => {
                self.location.clear();
                (None, Note::LocationStopped)
            }
            REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION => match hotspot.network() {
                Ok(wifi) => (
                    Some(wifi_configuration(&wifi)),
                    Note::WifiSent {
                        ssid: wifi.ssid,
                        channel: wifi.channel,
                    },
                ),
                Err(e) => (None, Note::WifiUnavailable(e)),
            },
            // The iPhone says so when it has no session: at first, and
            // again once one has ended, refused or lost, on the same link.
            CARPLAY_AVAILABILITY if wireless_available(message) => {
                // Only poll can send a pending display restart. An early
                // availability must neither skip the pause nor queue a retry.
                if self.restart.pending() {
                    self.waiting = false;
                    return Ok((None, Note::SessionStarting));
                }
                if self
                    .restarting_until
                    .is_some_and(|until| Instant::now() < until)
                {
                    self.waiting = true;
                    return Ok((None, Note::SessionStarting));
                }
                if hotspot.held() {
                    self.waiting = true;
                    (None, Note::SessionHeld)
                } else if hotspot.busy() {
                    self.waiting = true;
                    (None, Note::SessionWaits)
                } else {
                    self.waiting = false;
                    self.start(hotspot, false)
                }
            }
            _ => (None, Note::Other(describe(message))),
        })
    }

    /// After a display change the car initiates the start on the same link,
    /// even if the phone has not repeated CarPlayAvailability. Wait until
    /// the old connection has dropped its streams and released the view.
    pub fn poll(&mut self, hotspot: &impl Hotspot) -> Option<(Option<Message>, Note)> {
        self.poll_at(hotspot, Instant::now())
    }

    pub(crate) fn poll_at(
        &mut self,
        hotspot: &impl Hotspot,
        now: Instant,
    ) -> Option<(Option<Message>, Note)> {
        let restarting = self.restart.pending();
        if let Some(until) = self.restarting_until {
            if hotspot.busy() {
                self.waiting = false;
            } else if now < until && !restarting {
                return None;
            }
            self.restarting_until = None;
        }
        if restarting {
            self.waiting = false;
        } else {
            self.restart_ready_at = None;
            if !self.waiting {
                return None;
            }
        }
        if hotspot.held() {
            self.restart_ready_at = None;
            self.restart.cancel();
            return None;
        }
        if hotspot.busy() {
            self.restart_ready_at = None;
            return None;
        }
        if restarting {
            let ready = self.restart_ready_at.get_or_insert(now + DISPLAY_SETTLE);
            if now < *ready {
                return None;
            }
            self.restart_ready_at = None;
            // Takeover, Disconnect or a spontaneous connection can cancel
            // the request even while we check the receiver.
            if !self.restart.take() {
                return None;
            }
        }
        self.waiting = false;
        Some(self.start(hotspot, restarting))
    }

    /// CarPlayStartSession, to the receiver on the hotspot.
    fn start(&mut self, hotspot: &impl Hotspot, restarting: bool) -> (Option<Message>, Note) {
        match hotspot.session(&self.restart) {
            Ok(start) => {
                if restarting {
                    self.restarting_until = Some(Instant::now() + START_GRACE);
                }
                let note = Note::SessionStarted {
                    address: start.address.clone(),
                    port: start.port,
                    again: self.starts > 0,
                    display_change: restarting,
                };
                self.starts += 1;
                let mutual = OFFERS_MUTUAL_AUTHENTICATION
                    && self.coprocessor.protocol_major == MUTUAL_AUTHENTICATION_PROTOCOL;
                (Some(carplay_start_session(&start, mutual)), note)
            }
            Err(e) => (None, Note::SessionUnavailable(e)),
        }
    }
}
