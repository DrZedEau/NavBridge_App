//! The Bluetooth thread: it brings NavBridge's services up and down with
//! wireless mode, opens and closes pairing, lists the paired phones for the
//! menu, and calls paired phones in turn.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::agent::Agent;
use super::bluez::{
    adapter, already_open, devices, hands_free_runs, offer_headset, paired_phones, register_agent,
    register_services, unregister_agent, unregister_services, Device, Device1ProxyBlocking, AGENT,
    CARPLAY_PROFILE, HANDS_FREE_GATEWAY_UUID, HEADSET_GATEWAY_UUID, HEADSET_PROFILE,
    IAP2_CLIENT_PROFILE, IAP2_PROFILE, WIRELESS_PROFILE,
};
use super::profiles::{CarPlayProfile, HeadsetProfile, WirelessProfile, HOTSPOT_WAIT};
use super::{Phone, Request, Shared, Update, PAIRING_TIME};
use crate::services::carplay::{keys::LongTermKey, Accessory, IAP2_DEVICE_UUID};
use crate::services::wifi;
use tracing::{debug, info, warn};
use zbus::blocking::Connection;
use zbus::proxy::CacheProperties;
use zbus::zvariant::OwnedObjectPath;

/// How often paired phones are called while no phone is connected.
pub(super) const CALL_INTERVAL: Duration = Duration::from_secs(20);

/// How long a phone that answered the call has to connect its Android Auto,
/// usually under a second, before the next paired phone is called.
pub(super) const ANSWER_TO_SETUP: Duration = Duration::from_secs(3);

/// The menu asks for the phones every 2 s while it shows them: they are listed
/// again at most this often.
pub(super) const PHONES_REFRESH: Duration = Duration::from_secs(1);

pub(super) const RETRY: Duration = Duration::from_secs(10);

pub(super) const TICK: Duration = Duration::from_secs(1);

pub(super) struct Worker {
    pub(super) shared: Arc<Mutex<Shared>>,
    pub(super) connection: Option<Connection>,
    /// The Bluetooth name, as the hotspot's: NavBridge-984B.
    pub(super) name: String,
    /// settings.toml's: the one phone called, by address, while it is paired.
    pub(super) default_phone: Option<String>,
    pub(super) wireless: bool,
    /// Phones are called once the hotspot they will join is up, or while it
    /// starts, until `early_until`.
    pub(super) hotspot: bool,
    /// For the phones' setup, which waits for the hotspot.
    pub(super) watch: wifi::HotspotWatch,
    /// Wireless CarPlay, with core.toml's `[carplay] enabled`.
    pub(super) carplay: Option<Arc<Accessory>>,
    /// Saved pairings are still removable with CarPlay disabled.
    pub(super) carplay_key: PathBuf,
    pub(super) early_until: Option<Instant>,
    pub(super) session: bool,
    /// The agent and profiles are registered with BlueZ.
    pub(super) registered: bool,
    /// The headset service is offered: only while bluez-alsa does not run.
    pub(super) headset: bool,
    /// The agent alone is registered, for pairing while wireless mode is off.
    pub(super) agent: bool,
    /// Phones can find NavBridge and pair.
    pub(super) pairing: bool,
    /// The devices paired as pairing opened: another is a new phone.
    pub(super) paired_before: Vec<OwnedObjectPath>,
    /// The devices that connected while pairing is open, logged once each.
    pub(super) seen: Vec<OwnedObjectPath>,
    pub(super) next_setup: Instant,
    pub(super) phones: Vec<Phone>,
    pub(super) next_refresh: Instant,
    pub(super) next_call: Instant,
    pub(super) calling: Arc<AtomicBool>,
    /// A phone answered the latest round of calls.
    pub(super) answered: Arc<AtomicBool>,
}

/// The phones to call: the default one while it is paired, else every one.
pub(super) fn to_call(phones: &[Phone], default: Option<&str>) -> Vec<Phone> {
    let chosen = default.and_then(|address| {
        phones
            .iter()
            .find(|phone| phone.address.eq_ignore_ascii_case(address))
    });
    match chosen {
        Some(phone) => vec![phone.clone()],
        None => phones.to_vec(),
    }
}

/// A device paired since pairing opened, whichever way it paired.
pub(super) fn newly_paired<'a>(
    before: &[OwnedObjectPath],
    now: &'a [Device],
) -> Option<&'a Device> {
    now.iter()
        .find(|device| device.paired && !before.contains(&device.path))
}

/// Calls the phones one after another until one's Android Auto connects: a
/// phone that answered gets `setup_time` for that before the next is called,
/// so that two phones do not set up at once. A phone already connected on
/// the service called, as a hands-free connection stays open, counts as
/// answered.
pub(super) fn call_in_turn<P>(
    phones: &[(P, String)],
    shared: &Mutex<Shared>,
    answered: &AtomicBool,
    setup_time: Duration,
    mut call: impl FnMut(&P) -> zbus::Result<()>,
) {
    let joining = || shared.lock().unwrap().is_joining();
    let mut answered_at: Option<Instant> = None;
    for (path, name) in phones {
        if let Some(at) = answered_at {
            while at.elapsed() < setup_time && !joining() {
                thread::sleep(Duration::from_millis(50));
            }
        }
        if joining() {
            debug!(phone = %name, "a phone is setting up wireless Android Auto or CarPlay: not called");
            break;
        }
        let started = Instant::now();
        let result = call(path);
        let ms = started.elapsed().as_millis() as u64;
        // Fails while the phone is away; the next round tries again.
        match result {
            Ok(()) => {
                answered.store(true, Ordering::Relaxed);
                answered_at = Some(Instant::now());
                info!(phone = %name, ms, "called the phone over Bluetooth");
            }
            Err(zbus::Error::MethodError(error, _, _)) if already_open(error.as_str()) => {
                answered.store(true, Ordering::Relaxed);
                answered_at = Some(Instant::now());
                debug!(phone = %name, %error, "the phone is already connected: not called again");
            }
            Err(e) => debug!(%e, phone = %name, ms, "the phone did not answer"),
        }
    }
}

impl Worker {
    pub(super) fn run(mut self, requests: Receiver<Request>) {
        loop {
            match requests.recv_timeout(TICK) {
                Ok(Request::Update(update)) => self.update(update),
                // Again while open: the adapter's own time restarts with ours.
                Ok(Request::Pair) => self.open_pairing(),
                // The tick closes it.
                Ok(Request::ClosePairing) => {}
                Ok(Request::ListPhones) => {
                    if Instant::now() >= self.next_refresh {
                        self.refresh_phones();
                    }
                }
                Ok(Request::Disconnect(device)) => self.disconnect(&device),
                Ok(Request::Forget(device)) => self.forget(&device),
                Ok(Request::Prefer(address)) => self.default_phone = address,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    if self.pairing {
                        self.close_pairing();
                    }
                    if self.wireless {
                        self.down();
                    }
                    return;
                }
            }
            self.tick();
        }
    }

    pub(super) fn update(&mut self, update: Update) {
        let Update {
            wireless,
            hotspot,
            session,
        } = update;
        self.session = session;
        if hotspot && !self.hotspot && !self.answered.load(Ordering::Relaxed) {
            // Call at once: phones can join now. A phone that answered an
            // early call is already setting up.
            self.next_call = Instant::now();
        }
        self.hotspot = hotspot;
        if wireless != self.wireless {
            self.wireless = wireless;
            if wireless {
                if let Some(accessory) = &self.carplay {
                    accessory.set_wireless(true);
                }
                // Turned on again, wireless mode calls every phone afresh.
                {
                    let mut shared = self.shared.lock().unwrap();
                    shared.turned_away.clear();
                    shared.aa_setups = Some(Default::default());
                }
                self.early_until = Some(Instant::now() + HOTSPOT_WAIT);
                self.up();
            } else {
                self.down();
            }
        }
    }

    pub(super) fn tick(&mut self) {
        let now = Instant::now();
        if self.wireless && !self.registered && now >= self.next_setup {
            self.up();
        }
        if self.pairing {
            self.watch_pairing();
        }
        // While pairing is open, paired phones are not called: the user is
        // pairing another one.
        let (joining, pairing) = {
            let shared = self.shared.lock().unwrap();
            (shared.is_joining(), shared.pairing())
        };
        if self.pairing && !pairing {
            self.close_pairing();
            self.next_call = now;
        }
        let early = self.early_until.is_some_and(|until| now < until);
        if self.registered
            && (self.hotspot || early)
            && !self.session
            && !joining
            && !pairing
            && now >= self.next_call
        {
            self.next_call = now + CALL_INTERVAL;
            self.call_phones();
        }
    }

    pub(super) fn up(&mut self) {
        self.next_setup = Instant::now() + RETRY;
        match self.register() {
            Ok(channel) => {
                info!(
                    name = %self.name,
                    channel,
                    carplay = self.carplay.is_some(),
                    hands_free = !self.headset,
                    "Bluetooth ready for wireless Android Auto"
                );
                self.registered = true;
                // The agent is registered with the profiles now.
                self.agent = false;
                self.next_call = Instant::now();
            }
            Err(e) => warn!(%e, "Bluetooth setup for wireless Android Auto failed"),
        }
    }

    /// Returns the RFCOMM channel of the Android Auto wireless service.
    pub(super) fn register(&mut self) -> zbus::Result<u8> {
        let connection = self.connection()?;
        let adapter = adapter(&connection)?;
        adapter.set_powered(true)?;
        adapter.set_alias(&self.name)?;
        let headset = !hands_free_runs(&connection);
        let channel = register_services(&connection, self.carplay.is_some(), headset)?;
        self.headset = headset;
        Ok(channel)
    }

    pub(super) fn down(&mut self) {
        self.shared.lock().unwrap().close_setups();
        if let Some(accessory) = &self.carplay {
            accessory.set_wireless(false);
        }
        if let Some(connection) = &self.connection {
            if let Err(e) = unregister_services(connection) {
                debug!(%e, "Bluetooth services already gone");
            }
            // Pairing stays open until its time is up.
            if self.pairing {
                match register_agent(connection) {
                    Ok(()) => self.agent = true,
                    Err(e) => warn!(%e, "Bluetooth pairing agent gone with wireless mode"),
                }
            }
        }
        self.registered = false;
        self.headset = false;
        let mut shared = self.shared.lock().unwrap();
        let closed = shared.close_iap2();
        if closed > 0 {
            info!(
                links = closed,
                "CarPlay: iPhones' iAP2 links closed with wireless mode"
            );
        }
        info!("Bluetooth off for wireless Android Auto");
    }

    /// The D-Bus connection, with NavBridge's agent and profiles served on it.
    pub(super) fn connection(&mut self) -> zbus::Result<Connection> {
        if let Some(connection) = &self.connection {
            return Ok(connection.clone());
        }
        let connection = Connection::system()?;
        {
            let server = connection.object_server();
            server.at(AGENT, Agent(self.shared.clone()))?;
            let wireless = WirelessProfile(self.shared.clone(), self.watch.clone());
            server.at(WIRELESS_PROFILE, wireless)?;
            server.at(HEADSET_PROFILE, HeadsetProfile)?;
            if let Some(accessory) = &self.carplay {
                for (path, service) in [
                    (IAP2_PROFILE, "the iAP2 service"),
                    (CARPLAY_PROFILE, "the CarPlay service"),
                    (IAP2_CLIENT_PROFILE, "its own iAP2 service"),
                ] {
                    let profile = CarPlayProfile {
                        shared: self.shared.clone(),
                        accessory: accessory.clone(),
                        hotspot: self.watch.clone(),
                        service,
                    };
                    server.at(path, profile)?;
                }
            }
        }
        self.connection = Some(connection.clone());
        Ok(connection)
    }

    /// Makes NavBridge visible and pairable, with the agent registered even
    /// while wireless mode is off; start_pairing has already set when that
    /// ends.
    pub(super) fn open_pairing(&mut self) {
        match self.make_pairable() {
            Ok((discoverable, pairable)) => {
                if !self.pairing {
                    info!(
                        name = %self.name,
                        seconds = PAIRING_TIME.as_secs(),
                        discoverable,
                        pairable,
                        "Bluetooth pairing open"
                    );
                    let devices = self.connection.as_ref().map(devices);
                    self.paired_before = match devices {
                        Some(Ok(devices)) => devices
                            .into_iter()
                            .filter(|device| device.paired)
                            .map(|device| device.path)
                            .collect(),
                        _ => Vec::new(),
                    };
                    self.seen.clear();
                }
                self.pairing = true;
            }
            Err(e) => {
                warn!(%e, "could not open Bluetooth pairing");
                self.shared.lock().unwrap().pairing_until = None;
                if self.pairing {
                    self.close_pairing();
                } else if let (true, Some(connection)) = (self.agent, &self.connection) {
                    let _ = unregister_agent(connection);
                    self.agent = false;
                }
            }
        }
    }

    /// Returns whether the adapter now says it is discoverable and pairable.
    pub(super) fn make_pairable(&mut self) -> zbus::Result<(bool, bool)> {
        let connection = self.connection()?;
        let adapter = adapter(&connection)?;
        if !self.registered && !self.agent {
            adapter.set_powered(true)?;
            adapter.set_alias(&self.name)?;
            register_agent(&connection)?;
            self.agent = true;
        }
        let seconds = PAIRING_TIME.as_secs() as u32;
        adapter.set_pairable_timeout(seconds)?;
        adapter.set_discoverable_timeout(seconds)?;
        adapter.set_pairable(true)?;
        adapter.set_discoverable(true)?;
        Ok((adapter.discoverable()?, adapter.pairable()?))
    }

    /// While pairing is open: logs the devices that connect, and once a new
    /// phone has paired, however it did, trusts it and closes pairing.
    pub(super) fn watch_pairing(&mut self) {
        let Some(connection) = self.connection.clone() else {
            return;
        };
        let devices = match devices(&connection) {
            Ok(devices) => devices,
            Err(e) => return debug!(%e, "could not list Bluetooth devices"),
        };
        for device in devices.iter().filter(|device| device.connected) {
            if !self.seen.contains(&device.path) {
                self.seen.push(device.path.clone());
                info!(device = %device.name, paired = device.paired, "Bluetooth device connected while pairing is open");
            }
        }
        let Some(phone) = newly_paired(&self.paired_before, &devices) else {
            return;
        };
        if !self.trust(&phone.path) {
            warn!(phone = %phone.name, "the new Bluetooth phone could not be trusted");
        }
        // One phone at a time: pairing closes once it has paired.
        self.shared.lock().unwrap().pairing_until = None;
        self.refresh_phones();
    }

    /// Phones can no longer find NavBridge or pair with it.
    pub(super) fn close_pairing(&mut self) {
        self.pairing = false;
        let Some(connection) = &self.connection else {
            return;
        };
        if let Ok(adapter) = adapter(connection) {
            let _ = adapter.set_discoverable(false);
            let _ = adapter.set_pairable(false);
        }
        if std::mem::take(&mut self.agent) {
            let _ = unregister_agent(connection);
        }
        info!("Bluetooth pairing closed");
    }

    /// Trusts a phone once BlueZ has paired it. Returns whether it is paired.
    pub(super) fn trust(&self, device: &OwnedObjectPath) -> bool {
        let Some(connection) = &self.connection else {
            return false;
        };
        let paired = || -> zbus::Result<bool> {
            let phone = Device1ProxyBlocking::builder(connection)
                .path(device.as_str())?
                .cache_properties(CacheProperties::No)
                .build()?;
            if !phone.paired()? {
                return Ok(false);
            }
            phone.set_trusted(true)?;
            info!(phone = %phone.alias().unwrap_or_default(), "Bluetooth phone paired");
            Ok(true)
        };
        paired().unwrap_or(false)
    }

    /// Lists the paired phones again, for the calls and the menu.
    pub(super) fn refresh_phones(&mut self) {
        self.next_refresh = Instant::now() + PHONES_REFRESH;
        let connection = match self.connection() {
            Ok(connection) => connection,
            Err(e) => return debug!(%e, "could not list paired phones: no D-Bus"),
        };
        match paired_phones(&connection) {
            Ok(phones) => {
                self.shared.lock().unwrap().phones = phones.clone();
                self.phones = phones;
            }
            Err(e) => debug!(%e, "could not list paired phones"),
        }
    }

    /// Ends every connection with a phone: calls, audio, wireless Android
    /// Auto's, and an iPhone's CarPlay.
    pub(super) fn disconnect(&mut self, device: &OwnedObjectPath) {
        let disconnected = self.connection().and_then(|connection| {
            Device1ProxyBlocking::builder(&connection)
                .path(device.as_str())?
                .build()?
                .disconnect()
        });
        match disconnected {
            Ok(()) => info!(%device, "phone disconnected over Bluetooth"),
            Err(e) => warn!(%e, %device, "could not disconnect the phone"),
        }
        self.end_carplay(device, false);
        self.refresh_phones();
    }

    /// Ends what an iPhone runs over Wi-Fi, which its Bluetooth's end leaves
    /// up: its iAP2 links, then the CarPlay session it started, so that it
    /// cannot start one again.
    fn end_carplay(&self, device: &OwnedObjectPath, forget: bool) {
        let closed = self.shared.lock().unwrap().close_iap2_of(device);
        if closed > 0 {
            info!(%device, links = closed, "CarPlay: the iPhone's iAP2 links closed");
        }
        if forget {
            let result = match &self.carplay {
                Some(accessory) => accessory.forget(device.as_str()),
                None => LongTermKey::load(&self.carplay_key)
                    .and_then(|key| key.map_or(Ok(false), |key| key.forget(device.as_str()))),
            };
            match result {
                Ok(true) => info!(%device, "CarPlay: removed the iPhone's pairing"),
                Ok(false) => {}
                Err(e) => warn!(%device, %e, "CarPlay: could not remove the iPhone's pairing"),
            }
        } else if self
            .carplay
            .as_ref()
            .is_some_and(|accessory| accessory.end_session_of(device.as_str()))
        {
            info!(%device, "CarPlay: the iPhone's session ended, for the menu");
        }
    }

    /// Unpairs a phone through BlueZ, which ends its connections; it is then
    /// no longer listed, called or turned away.
    pub(super) fn forget(&mut self, device: &OwnedObjectPath) {
        let removed = self
            .connection()
            .and_then(|connection| adapter(&connection)?.remove_device(device));
        self.end_carplay(device, removed.is_ok());
        match removed {
            Ok(()) => info!(%device, "phone forgotten: BlueZ unpaired it"),
            Err(e) => warn!(%e, %device, "could not forget the phone"),
        }
        self.shared
            .lock()
            .unwrap()
            .turned_away
            .retain(|path| path != device);
        self.refresh_phones();
    }

    /// Calls the paired phones, or only the default one, on a thread of its
    /// own: a phone out of range takes seconds to fail. While bluez-alsa runs
    /// a phone is called on its hands-free service, a connection that stays
    /// open for calls, else as a headset. With CarPlay on, an iPhone is
    /// called on its own iAP2 service instead, which starts wireless CarPlay.
    /// Phones disconnected from the menu are left alone.
    pub(super) fn call_phones(&mut self) {
        self.refresh_phones();
        let Some(connection) = self.connection.clone() else {
            return;
        };
        let hands_free = hands_free_runs(&connection);
        // bluez-alsa may start or stop after the services were registered.
        if self.headset == hands_free {
            match offer_headset(&connection, !hands_free) {
                Ok(()) if hands_free => {
                    self.headset = false;
                    info!("bluez-alsa runs: phones are called on their hands-free service");
                }
                Ok(()) => {
                    self.headset = true;
                    info!("bluez-alsa stopped: phones are called as a headset");
                }
                Err(e) => debug!(%e, hands_free, "could not change the headset service"),
            }
        }
        let wake = if hands_free {
            HANDS_FREE_GATEWAY_UUID
        } else {
            HEADSET_GATEWAY_UUID
        };
        let turned_away = self.shared.lock().unwrap().turned_away.clone();
        let carplay = self.carplay.is_some();
        let phones: Vec<((OwnedObjectPath, &'static str), String)> =
            to_call(&self.phones, self.default_phone.as_deref())
                .into_iter()
                .filter(|phone| !turned_away.contains(&phone.path))
                .map(|phone| {
                    let service = if carplay && phone.iphone {
                        IAP2_DEVICE_UUID
                    } else {
                        wake
                    };
                    ((phone.path, service), phone.name)
                })
                .collect();
        if phones.is_empty() || self.calling.swap(true, Ordering::Relaxed) {
            return;
        }
        let (calling, answered) = (self.calling.clone(), self.answered.clone());
        let shared = self.shared.clone();
        answered.store(false, Ordering::Relaxed);
        let spawned = thread::Builder::new()
            .name("bluetooth-call".into())
            .spawn(move || {
                call_in_turn(
                    &phones,
                    &shared,
                    &answered,
                    ANSWER_TO_SETUP,
                    |(path, service)| {
                        Device1ProxyBlocking::builder(&connection)
                            .path(path.as_str())?
                            .build()?
                            .connect_profile(service)
                    },
                );
                calling.store(false, Ordering::Relaxed);
            });
        if spawned.is_err() {
            self.calling.store(false, Ordering::Relaxed);
        }
    }
}
