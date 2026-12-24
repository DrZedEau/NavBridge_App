//! Native CarPlay, with Apple's MFi authentication coprocessor on the board.
//!
//! An iPhone starts CarPlay only with an accessory whose coprocessor signs
//! its challenge. The layers, from the board up:
//!
//! 1. `mfi`: the coprocessor on I²C: its certificate and challenge
//!    signatures. Written.
//! 2. `iap2`: Apple's accessory protocol: its link (packets, the SYN
//!    exchange, numbered and acknowledged delivery), the control session's
//!    messages, authentication, identification, and the hotspot's network for
//!    the iPhone. Written.
//! 3. Transports: wireless, as the board has no USB port for phones. iAP2
//!    runs over Bluetooth RFCOMM (`bluetooth`): NavBridge offers the
//!    accessory's iAP2 service ([`IAP2_ACCESSORY_UUID`]) and the CarPlay one
//!    beside Android Auto's wireless service, and calls a paired iPhone's own
//!    iAP2 service ([`IAP2_DEVICE_UUID`]). Once identified, the iPhone gets
//!    the hotspot's network, and CarPlayStartSession sends it to the car's
//!    receiver there (`receiver`): the session runs over Wi-Fi. When it asks,
//!    the iPhone also gets the car's position over iAP2: the GNSS receiver's
//!    NMEA sentences, as gpsd gives them (`location`). Wired, `usb`
//!    puts an iPhone in its CarPlay configuration; nothing uses it.
//! 4. The CarPlay session over IP, at the receiver, which mDNS announces:
//!    pairing with the car's long-term key (`keys`, `pairing`, on `srp` and
//!    `crypto`), the encrypted channel (`channel`), then the session itself
//!    (`session`, its property lists in `bplist`): auth-setup with the
//!    coprocessor, GET /info, and SETUP's event channel, timing, and screen
//!    and audio streams (`streams`). The screen's H.264 shows in the
//!    projection's view, through a decoder of its own, and the car's keys and
//!    touches go back as HID reports (`input`). The iPhone's sound, PCM,
//!    AAC-LC or Opus, plays on core.toml's [audio] playback device
//!    (`audio`): a call at the call volume, and media turned down while the
//!    iPhone speaks, as its duckAudio asks. Siri and calls hear the car's
//!    microphone, from its capture device (`microphone`). A session ends
//!    when the iPhone closes it, falls silent, or wireless mode ends. With
//!    its iAP2 link still up, either the iPhone's availability message or a
//!    display change can request a new session once the old streams close.
//!
//! The iPhone's video and the projection share the UI's projection view, and
//! the session keeps the same rules as Android Auto's: one phone at a time,
//! USB first.
//!
//! Hardware, for the board: the MFi coprocessor (Apple's MFi programme
//! supplies the part and its datasheet) on one of the Pi's I²C buses, at 3.3 V,
//! its address pin setting 0x10 or 0x11. On the NavBridge CM4 board it is on
//! the module's SDA0/SCL0 (pins 82 and 80), which a CM4 and a CM5 both show as
//! /dev/i2c-10: GPIO44/45 behind the i2c0 mux on a CM4 (dtparam=i2c_vc=on),
//! RP1's i2c6 on GPIO38/39 on a CM5 (dtparam=i2c_csi_dsi0=on). core.toml's
//! [carplay] names another bus or address. A GPIO that can power-cycle or reset
//! it lets the core recover a coprocessor that stops answering. The iPhone's
//! USB port stays on the Pi's USB host, as for Android Auto.
//!
//! With `[carplay] enabled`, wireless CarPlay runs as far as showing the
//! iPhone's screen and playing its sound. Android Auto's USB discovery leaves
//! Apple's devices alone,
//! though an iPhone's PTP interface looks like a phone to it.
//!
//! The protocol facts follow LIVI by Lasse Heitgres
//! (<https://github.com/f-io/LIVI>, GPL-3.0-or-later); NavBridge's code is its
//! own. LIVI's terms ask any work that contains its code, even translated, to
//! show "Based on LIVI by Lasse Heitgres (https://github.com/f-io/LIVI)" in
//! its legal notices and documentation: should code from it be ported, that
//! line goes in the README.

// The wired parts, which nothing uses yet.
#![allow(dead_code)]

pub mod audio;
pub mod bluetooth;
pub mod bplist;
pub mod channel;
pub mod crypto;
pub mod iap2;
pub mod input;
pub mod keys;
pub mod location;
pub mod mfi;
pub mod microphone;
pub mod pairing;
pub mod receiver;
pub mod session;
pub mod srp;
pub mod streams;
#[cfg(test)]
mod tests;
pub mod usb;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::services::android_auto::{CarPlayEndReason, ProjectionScreen};
use crate::services::wifi::HotspotWatch;
use audio::Devices;
use iap2::accessory::{Hotspot, Restart, StartSession, WifiConfiguration};
use iap2::identification::Identity;
use keys::LongTermKey;
use location::Location;
use receiver::{Announcement, Receiver};
use serde::Deserialize;
use tracing::warn;

/// The accessory's wireless iAP service, which an iPhone connects to.
pub const IAP2_ACCESSORY_UUID: &str = "00000000-deca-fade-deca-deafdecacaff";

/// An iPhone's own wireless iAP service, which the accessory connects to: a
/// paired device that lists it is an iPhone.
pub const IAP2_DEVICE_UUID: &str = "00000000-deca-fade-deca-deafdecacafe";

/// Offered beside the iAP2 service, for the iPhone to see a CarPlay car.
pub const CARPLAY_UUID: &str = "ec884348-cd41-40a2-9727-575d50bf1fd3";

/// What wireless CarPlay needs: core.toml's `[carplay]`, who the car is, its
/// long-term key, and its receiver on the hotspot.
pub struct Accessory {
    pub config: CarPlayConfig,
    pub identity: Identity,
    key: Result<Arc<LongTermKey>, String>,
    wireless: Mutex<Wireless>,
    /// Where the iPhone's screen shows, once the projection has started.
    screen: OnceLock<ProjectionScreen>,
    /// ALSA's devices for the iPhone's sound and the car's microphone; None,
    /// neither is used.
    sound: Option<Devices>,
    /// The GNSS receiver's sentences, for the iPhones that ask for the car's
    /// position.
    pub location: Location,
}

/// Starting the receiver and switching wireless mode off are serialized.
#[derive(Default)]
struct Wireless {
    enabled: bool,
    /// Invalidate outstanding iAP2 starts for one phone on Forget and for
    /// every phone when wireless mode ends.
    generation: u64,
    links: HashMap<String, u64>,
    receiver: Option<Receiver>,
}

impl Accessory {
    /// The car goes by `name`, as on Bluetooth and Wi-Fi: NavBridge-984B. Its
    /// long-term key is kept at `key`, and made there the first time. The
    /// iPhone's sound plays, and the car's microphone is captured, on ALSA's
    /// `sound` devices.
    pub fn new(config: CarPlayConfig, sound: Option<Devices>, name: String, key: &Path) -> Self {
        let key = LongTermKey::load_or_create(key).map(Arc::new);
        if let Err(e) = &key {
            warn!(%e, "CarPlay: no long-term key, so no iPhone is sent to the receiver");
        }
        Self {
            config,
            key,
            wireless: Mutex::default(),
            screen: OnceLock::new(),
            sound,
            location: Location::default(),
            identity: Identity {
                serial_number: name.clone(),
                name,
                model: "NavBridge".into(),
                manufacturer: "NavBridge".into(),
                firmware_version: env!("CARGO_PKG_VERSION").into(),
                hardware_version: "1.0".into(),
                language: "en".into(),
            },
        }
    }

    /// The iPhone's screen shows in `screen`, the projection's view, from
    /// the next receiver on.
    pub fn show_on(self: &Arc<Self>, screen: ProjectionScreen) {
        // The screen keeps one callback across wireless off/on cycles.
        // Look up the current receiver for handovers and display changes.
        let accessory = Arc::downgrade(self);
        screen.on_carplay_end_request(move |reason| {
            if let Some(accessory) = accessory.upgrade() {
                if let Some(receiver) = &accessory.wireless.lock().unwrap().receiver {
                    match reason {
                        CarPlayEndReason::DisplayChanged => receiver.restart_session(),
                        CarPlayEndReason::AndroidTakeover => receiver.end_sessions(),
                    }
                }
            }
        });
        let _ = self.screen.set(screen);
    }

    /// The first iPhone starts the receiver. Switching off releases its
    /// listener, sessions and mDNS announcement before the next start.
    pub fn set_wireless(&self, enabled: bool) {
        let mut wireless = self.wireless.lock().unwrap();
        wireless.enabled = enabled;
        if !enabled {
            wireless.links.clear();
            wireless.receiver = None;
        }
    }

    pub fn wireless_generation(&self, iphone: &str) -> Option<u64> {
        let mut wireless = self.wireless.lock().unwrap();
        if !wireless.enabled {
            return None;
        }
        if let Some(generation) = wireless.links.get(iphone) {
            return Some(*generation);
        }
        wireless.generation = wireless.generation.wrapping_add(1);
        let generation = wireless.generation;
        wireless.links.insert(iphone.into(), generation);
        Some(generation)
    }

    /// Cancel pending starts and end only this Bluetooth device's connections.
    /// Return whether it was the current phone or had open connections.
    pub fn end_session_of(&self, iphone: &str) -> bool {
        let mut wireless = self.wireless.lock().unwrap();
        wireless.links.remove(iphone);
        wireless
            .receiver
            .as_ref()
            .is_some_and(|receiver| receiver.end_session_of(iphone))
    }

    pub fn forget(&self, iphone: &str) -> Result<bool, String> {
        self.end_session_of(iphone);
        self.key.as_ref().map_err(Clone::clone)?.forget(iphone)
    }

    /// How many times CarPlay gave the projection to an Android phone, for
    /// an iPhone's iAP2 link that opens now.
    pub fn carplay_gave(&self) -> u64 {
        self.screen.get().map_or(0, ProjectionScreen::carplay_gave)
    }

    /// How many connections the receiver has now; none before it listens.
    pub fn connected(&self) -> usize {
        self.wireless
            .lock()
            .unwrap()
            .receiver
            .as_ref()
            .map_or(0, Receiver::connected)
    }

    /// The hotspot lookup can outlast the iAP2 link that requested it.
    fn listen(
        &self,
        generation: u64,
        iphone: &str,
        restart: &Restart,
        start: impl FnOnce() -> Result<Receiver, String>,
    ) -> Result<u16, String> {
        let mut wireless = self.wireless.lock().unwrap();
        if wireless.links.get(iphone) != Some(&generation) {
            return Err("the Bluetooth link ended during CarPlay setup".into());
        }
        let receiver = match &wireless.receiver {
            Some(receiver) => receiver,
            None => wireless.receiver.insert(start()?),
        };
        receiver.expect_phone(iphone, restart);
        Ok(receiver.port)
    }
}

/// The hotspot as an iPhone's iAP2 link sees it: it waits up to `wait` for
/// the hotspot to be up.
pub struct OnHotspot<'a> {
    pub accessory: &'a Accessory,
    pub generation: u64,
    pub watch: &'a HotspotWatch,
    pub wait: Duration,
    /// The Bluetooth adapter's address, as written, which GET /info gives.
    pub bluetooth: Option<[u8; 6]>,
    /// [`Accessory::carplay_gave`] when the link opened: an Android phone
    /// that took the projection since holds the iPhone's session.
    pub born: u64,
    /// The iPhone's Bluetooth device, whose session the menu's Disconnect
    /// ends.
    pub iphone: String,
}

impl OnHotspot<'_> {
    fn up(&self) -> Result<crate::services::wifi::Hotspot, String> {
        if !self.watch.wait(self.wait) {
            return Err(format!(
                "the hotspot was not up within {} s",
                self.wait.as_secs()
            ));
        }
        self.watch.details()
    }
}

impl Hotspot for OnHotspot<'_> {
    fn network(&self) -> Result<WifiConfiguration, String> {
        let hotspot = self.up()?;
        Ok(WifiConfiguration {
            ssid: hotspot.ssid,
            passphrase: hotspot.key,
            channel: hotspot.channel,
        })
    }

    fn session(&self, restart: &Restart) -> Result<StartSession, String> {
        let hotspot = self.up()?;
        let key = self.accessory.key.as_ref().map_err(Clone::clone)?;
        // The link-local address, as iPhones are given; without one, the
        // IPv4 address, to see what the iPhone makes of it.
        let address = match self.watch.link_local() {
            Some(address) => address.to_string(),
            None => {
                warn!(
                    interface = self.watch.interface(),
                    "CarPlay: the hotspot has no IPv6 link-local address"
                );
                hotspot.address.to_string()
            }
        };
        let device_id = hotspot.bssid.to_uppercase();
        let port = self
            .accessory
            .listen(self.generation, &self.iphone, restart, || {
                Receiver::start(
                    &Announcement {
                        name: self.accessory.identity.name.clone(),
                        interface: self.watch.interface().into(),
                        device_id: device_id.clone(),
                        public_key: key.public_hex(),
                        pairing_id: key.pairing_id.clone(),
                        bluetooth: self.bluetooth.map(|address| {
                            address
                                .iter()
                                .map(|byte| format!("{byte:02X}"))
                                .collect::<Vec<_>>()
                                .join(":")
                        }),
                    },
                    key.clone(),
                    self.accessory.config.clone(),
                    self.accessory.screen.get().cloned(),
                    self.accessory.sound.clone(),
                )
            })?;
        Ok(StartSession {
            network: WifiConfiguration {
                ssid: hotspot.ssid,
                passphrase: hotspot.key,
                channel: hotspot.channel,
            },
            address,
            port,
            device_id,
            public_key: key.public_hex(),
            source_version: receiver::SOURCE_VERSION.into(),
        })
    }

    fn busy(&self) -> bool {
        self.accessory.connected() > 0
            || self
                .accessory
                .screen
                .get()
                .is_some_and(ProjectionScreen::carplay_has_view)
    }

    fn held(&self) -> bool {
        self.accessory
            .screen
            .get()
            .is_some_and(|screen| screen.iphone_waits(self.born))
    }
}

/// `[carplay]` in core.toml.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct CarPlayConfig {
    pub enabled: bool,
    /// The I²C bus the coprocessor is on.
    pub mfi_bus: PathBuf,
    /// The coprocessor's address on it; without one, 0x10 then 0x11, as its
    /// address pin sets.
    pub mfi_address: Option<u16>,
}

impl Default for CarPlayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mfi_bus: PathBuf::from("/dev/i2c-10"),
            mfi_address: None,
        }
    }
}

impl CarPlayConfig {
    /// I²C's 7-bit addresses, less those the bus reserves.
    const ADDRESSES: std::ops::RangeInclusive<u16> = 0x08..=0x77;

    pub fn check(&self) -> Result<(), String> {
        match self.mfi_address {
            Some(address) if !Self::ADDRESSES.contains(&address) => Err(format!(
                "carplay.mfi_address must be a 7-bit I2C address, 0x08 to 0x77, not 0x{address:02X}"
            )),
            _ => Ok(()),
        }
    }

    /// The addresses the coprocessor is looked for at, in turn.
    pub fn mfi_addresses(&self) -> Vec<u16> {
        match self.mfi_address {
            Some(address) => vec![address],
            None => mfi::ADDRESSES.to_vec(),
        }
    }
}
