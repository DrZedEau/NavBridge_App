//! Bluetooth for wireless Android Auto and calls, through BlueZ over D-Bus.
//! While wireless mode is on, NavBridge offers the Android Auto wireless
//! service and a headset service, and calls paired phones as a headset: that
//! makes Android Auto on the phone connect to the wireless service, where the
//! handshake sends it to the hotspot. Phones pair while the CD changer menu's
//! Pair phone is open, wireless mode on or off: NavBridge accepts any phone,
//! as the car's screen has no code to compare, and closes pairing once a new
//! one has paired. `bluetoothctl` on the Pi pairs them too.
//!
//! With core.toml's `[carplay] enabled`, NavBridge also offers wireless
//! CarPlay's iAP2 services and calls a paired iPhone's own iAP2 service rather
//! than its headset gateway: iAP2 then runs over that link (see
//! `services::carplay::bluetooth`), up to the hotspot's network.

mod agent;
mod bluez;
mod profiles;
mod rfcomm;
#[cfg(test)]
mod tests;
mod worker;

pub use bluez::{connect_hands_free, hands_free_address, paired};

use std::cell::Cell;
use std::collections::HashMap;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::services::carplay::Accessory;
use crate::services::wifi;
use navbridge_common::{PairedPhone, PhoneId};
use tracing::info;
use worker::Worker;
use zbus::zvariant::OwnedObjectPath;

/// How long phones can find NavBridge and pair once Pair phone is pressed.
const PAIRING_TIME: Duration = Duration::from_secs(120);

/// State shared with the D-Bus objects, which run on zbus's own thread.
#[derive(Default)]
struct Shared {
    /// Until when phones can find NavBridge and pair.
    pairing_until: Option<Instant>,
    /// A phone that got the hotspot's details, until it should have joined.
    joining: Option<(String, Instant)>,
    /// The phone that last got the hotspot's details: the wireless session's.
    last_setup: Option<OwnedObjectPath>,
    /// Only Android Auto setup channels, never hands-free connections.
    /// None while wireless mode is off.
    aa_setups: Option<HashMap<u64, UnixStream>>,
    next_setup_id: u64,
    /// The paired phones, as BlueZ last listed them, for the menu.
    phones: Vec<Phone>,
    /// Phones disconnected from the menu: they are not called, and their
    /// Android Auto is turned away, until wireless mode is next turned on.
    turned_away: Vec<OwnedObjectPath>,
    /// iPhones' open iAP2 links, by a number of their own, with their
    /// iPhone: while one is open, no phone is called, and wireless mode's
    /// end, or the menu's Disconnect of their iPhone, closes them.
    iap2_links: HashMap<u64, (OwnedObjectPath, UnixStream)>,
    next_iap2_link: u64,
}

impl Shared {
    /// Only queue paths from the current paired list, never a path supplied
    /// directly by a client or a device now occupying a former row.
    fn selected_phone(&self, id: &PhoneId) -> Option<Phone> {
        self.phones
            .iter()
            .find(|phone| phone.path.as_str() == id.0)
            .cloned()
    }

    fn open_setup(&mut self, link: UnixStream) -> Option<u64> {
        let setups = self.aa_setups.as_mut()?;
        self.next_setup_id += 1;
        setups.insert(self.next_setup_id, link);
        Some(self.next_setup_id)
    }

    fn setup_active(&self, id: u64) -> bool {
        self.aa_setups
            .as_ref()
            .is_some_and(|links| links.contains_key(&id))
    }

    /// An old setup cannot publish a result after wireless mode is restarted.
    fn finish_setup(&mut self, id: u64) -> bool {
        self.aa_setups
            .as_mut()
            .is_some_and(|setups| setups.remove(&id).is_some())
    }

    fn close_setups(&mut self) {
        if let Some(setups) = self.aa_setups.take() {
            for link in setups.into_values() {
                let _ = link.shutdown(Shutdown::Both);
            }
        }
        self.joining = None;
        self.last_setup = None;
    }

    fn pairing(&self) -> bool {
        self.pairing_until
            .is_some_and(|until| Instant::now() < until)
    }

    /// A phone's Android Auto connected over Bluetooth and is on its way to
    /// the hotspot, or an iPhone's iAP2 link is open: no phone is called.
    fn is_joining(&self) -> bool {
        !self.iap2_links.is_empty()
            || self
                .joining
                .as_ref()
                .is_some_and(|(_, until)| Instant::now() < *until)
    }

    /// Keeps the iAP2 link of the iPhone `device`; returns its number.
    fn open_iap2(&mut self, device: OwnedObjectPath, link: UnixStream) -> u64 {
        self.next_iap2_link += 1;
        self.iap2_links.insert(self.next_iap2_link, (device, link));
        self.next_iap2_link
    }

    /// Closes the iPhones' iAP2 links; returns how many were open.
    fn close_iap2(&mut self) -> usize {
        let count = self.iap2_links.len();
        for (_, (_, link)) in self.iap2_links.drain() {
            let _ = link.shutdown(Shutdown::Both);
        }
        count
    }

    /// Closes the iAP2 links of the iPhone `device`; returns how many were
    /// open.
    fn close_iap2_of(&mut self, device: &OwnedObjectPath) -> usize {
        let before = self.iap2_links.len();
        self.iap2_links.retain(|_, (iphone, link)| {
            let closes = iphone == device;
            if closes {
                let _ = link.shutdown(Shutdown::Both);
            }
            !closes
        });
        before - self.iap2_links.len()
    }
}

/// What the Bluetooth thread follows: wireless mode, the hotspot, and whether
/// a phone has a session.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Update {
    wireless: bool,
    hotspot: bool,
    session: bool,
}

enum Request {
    Update(Update),
    Pair,
    ClosePairing,
    /// List the paired phones again, for the menu.
    ListPhones,
    /// Ends a phone's Bluetooth connection.
    Disconnect(OwnedObjectPath),
    /// Unpairs a phone: BlueZ removes it.
    Forget(OwnedObjectPath),
    /// The one phone to call, by its address, or every paired phone.
    Prefer(Option<String>),
}

pub struct BluetoothService {
    requests: Option<Sender<Request>>,
    shared: Arc<Mutex<Shared>>,
    /// The last update sent, so that unchanged ones are not.
    last: Cell<Option<Update>>,
    worker: Option<JoinHandle<()>>,
}

impl BluetoothService {
    /// Nothing reaches BlueZ until wireless mode is first turned on, pairing
    /// opens, or the menu lists the phones. Only `default_phone` is called,
    /// while it is paired. With `carplay`, iPhones start wireless CarPlay.
    pub fn start(
        hotspot: wifi::HotspotWatch,
        default_phone: Option<String>,
        carplay: Option<Arc<Accessory>>,
        carplay_key: PathBuf,
    ) -> Self {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let (requests, received) = mpsc::channel();
        let worker = Worker {
            shared: shared.clone(),
            connection: None,
            name: hotspot.unit_name(),
            default_phone,
            wireless: false,
            hotspot: false,
            watch: hotspot,
            carplay,
            carplay_key,
            early_until: None,
            session: false,
            registered: false,
            headset: false,
            agent: false,
            pairing: false,
            paired_before: Vec::new(),
            seen: Vec::new(),
            next_setup: Instant::now(),
            phones: Vec::new(),
            next_refresh: Instant::now(),
            next_call: Instant::now(),
            calling: Arc::new(AtomicBool::new(false)),
            answered: Arc::new(AtomicBool::new(false)),
        };
        let worker = thread::Builder::new()
            .name("bluetooth".into())
            .spawn(move || worker.run(received))
            .expect("start the Bluetooth thread");
        Self {
            requests: Some(requests),
            shared,
            last: Cell::new(None),
            worker: Some(worker),
        }
    }

    /// Bluetooth is up while wireless mode is on; paired phones are called
    /// while the hotspot is up and no phone has a session.
    pub fn update(&self, wireless: bool, hotspot: bool, session: bool) {
        let update = Update {
            wireless,
            hotspot,
            session,
        };
        if self.last.replace(Some(update)) != Some(update) {
            self.send(Request::Update(update));
        }
    }

    /// Opens pairing for PAIRING_TIME, shown at once; the Bluetooth thread
    /// closes it again if it cannot open.
    pub fn start_pairing(&self) {
        self.shared.lock().unwrap().pairing_until = Some(Instant::now() + PAIRING_TIME);
        self.send(Request::Pair);
    }

    /// Closes pairing before its time is up, also shown at once.
    pub fn stop_pairing(&self) {
        self.shared.lock().unwrap().pairing_until = None;
        self.send(Request::ClosePairing);
    }

    /// The seconds pairing stays open, while it is.
    pub fn pairing_left(&self) -> Option<u64> {
        let until = self.shared.lock().unwrap().pairing_until?;
        let left = until.saturating_duration_since(Instant::now());
        (!left.is_zero()).then(|| left.as_secs() + u64::from(left.subsec_nanos() > 0))
    }

    /// Lists the paired phones again, for `phones` a moment later.
    pub fn list_phones(&self) {
        self.send(Request::ListPhones);
    }

    /// Take names and identities from one BlueZ snapshot.
    pub fn phones(&self) -> Vec<PairedPhone> {
        let shared = self.shared.lock().unwrap();
        shared
            .phones
            .iter()
            .map(|phone| PairedPhone {
                id: PhoneId(phone.path.to_string()),
                name: phone.name.clone(),
            })
            .collect()
    }

    /// Ends the Bluetooth connection of the selected phone,
    /// which is then not called, and its Android Auto turned away, until
    /// wireless mode is next turned on. Returns whether it is the phone that
    /// set up the wireless session; none without such a phone.
    pub fn disconnect(&self, id: &PhoneId) -> Option<bool> {
        let (phone, in_session) = {
            let mut shared = self.shared.lock().unwrap();
            let phone = shared.selected_phone(id)?;
            if !shared.turned_away.contains(&phone.path) {
                shared.turned_away.push(phone.path.clone());
            }
            let in_session = shared.last_setup.as_ref() == Some(&phone.path);
            (phone, in_session)
        };
        info!(phone = %phone.name, "disconnecting the phone: it is not called until wireless mode is next turned on");
        self.send(Request::Disconnect(phone.path));
        Some(in_session)
    }

    /// Unpairs the selected phone. BlueZ removes it, which
    /// ends its connections, and it pairs again before it connects. A phone
    /// settings.toml names as the default stays so: while it is not paired,
    /// every paired phone is called, and it is the default again once it
    /// pairs again. Returns whether it is the phone that set up the wireless
    /// session; none without such a phone.
    pub fn forget(&self, id: &PhoneId) -> Option<bool> {
        let (phone, in_session) = {
            let shared = self.shared.lock().unwrap();
            let phone = shared.selected_phone(id)?;
            let in_session = shared.last_setup.as_ref() == Some(&phone.path);
            (phone, in_session)
        };
        info!(phone = %phone.name, "forgetting the phone: it pairs again before it connects");
        self.send(Request::Forget(phone.path));
        Some(in_session)
    }

    /// Calls only the selected phone from now on, while it is paired, or with
    /// none every paired phone. Returns the address for settings.toml's
    /// default_phone; none without such a phone.
    pub fn prefer(&self, id: Option<&PhoneId>) -> Option<Option<String>> {
        let address = match id {
            Some(id) => Some(self.shared.lock().unwrap().selected_phone(id)?.address),
            None => None,
        };
        self.send(Request::Prefer(address.clone()));
        Some(address)
    }

    fn send(&self, request: Request) {
        if let Some(requests) = &self.requests {
            let _ = requests.send(request);
        }
    }
}

impl Drop for BluetoothService {
    fn drop(&mut self) {
        // The worker then takes NavBridge's services off Bluetooth.
        self.requests.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// The identity of the phone at `address`, as the paired phones have it.
pub fn phone_id(address: &str) -> PhoneId {
    PhoneId(bluez::device_path(address))
}

/// A paired phone, as BlueZ lists it.
#[derive(Clone)]
struct Phone {
    path: OwnedObjectPath,
    /// As "64:9D:38:E1:B6:24".
    address: String,
    name: String,
    /// It offers its own iAP2 service: an iPhone.
    iphone: bool,
}
