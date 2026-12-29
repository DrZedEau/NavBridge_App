//! The phone's connection, shared over Bluetooth (Bluetooth tethering). BlueZ
//! says which phones are connected; NetworkManager, which has a connection
//! for each paired phone that can share its own, joins it and gets an address.
//!
//! Nothing says whether tethering is on: with it off, the phone takes the
//! connection and drops it within a moment. So a phone is tried now and then
//! while its Bluetooth is connected, but not while the car moves.

use std::collections::HashMap;
use std::ffi::CStr;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::backend::Core;
use tracing::{debug, info, warn};
use zbus::blocking::fdo::ObjectManagerProxy;
use zbus::blocking::Connection;
use zbus::zvariant::OwnedValue;

/// The phone's side of a shared connection: a network access point.
const NETWORK_ACCESS_POINT: &str = "00001116-0000-1000-8000-00805f9b34fb";
/// The kernel's name for a network over Bluetooth, before its number.
const INTERFACE: &str = "bnep";
/// Between tries of a phone just connected, when tethering is likely to come.
const SOON: Duration = Duration::from_secs(5);
const SOON_FOR: Duration = Duration::from_secs(120);
/// Between later tries.
const LATER: Duration = Duration::from_secs(20);

/// The Pi's address on the phone's network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Link {
    pub address: Ipv4Addr,
    mask: Ipv4Addr,
}

impl Link {
    pub fn new(address: impl Into<Ipv4Addr>, mask: impl Into<Ipv4Addr>) -> Self {
        Self {
            address: address.into(),
            mask: mask.into(),
        }
    }

    /// For development: an address that is there anyway, open to all it
    /// reaches.
    pub fn fixed(address: SocketAddrV4) -> Self {
        Self::new(*address.ip(), Ipv4Addr::UNSPECIFIED)
    }

    /// Whether `peer` is on the phone's network, and not on another of the
    /// Pi's networks.
    pub fn has(&self, peer: Ipv4Addr) -> bool {
        let network = |address: Ipv4Addr| u32::from(address) & u32::from(self.mask);
        network(peer) == network(self.address)
    }
}

/// The connection to a phone, while there is one.
pub fn current() -> Option<Link> {
    let mut list = std::ptr::null_mut();
    // SAFETY: getifaddrs fills the list, walked while it lives and then freed;
    // an address is read as IPv4 only when its family says so.
    unsafe {
        if libc::getifaddrs(&mut list) != 0 {
            return None;
        }
        let ipv4 = |address: *const libc::sockaddr| {
            (!address.is_null() && i32::from((*address).sa_family) == libc::AF_INET).then(|| {
                let address = address.cast::<libc::sockaddr_in>().read_unaligned();
                Ipv4Addr::from(u32::from_be(address.sin_addr.s_addr))
            })
        };
        let mut found = None;
        let mut entry = list;
        while !entry.is_null() && found.is_none() {
            let interface = &*entry;
            if CStr::from_ptr(interface.ifa_name)
                .to_string_lossy()
                .starts_with(INTERFACE)
            {
                found = ipv4(interface.ifa_addr)
                    .zip(ipv4(interface.ifa_netmask))
                    .map(|(address, mask)| Link::new(address, mask));
            }
            entry = interface.ifa_next;
        }
        libc::freeifaddrs(list);
        found
    }
}

/// Joins a phone whenever one shares its connection, for as long as the helper
/// runs; for the Pi's own use of its internet too while `internet` is on.
pub fn keep_joining(core: Arc<Core>, internet: Arc<AtomicBool>) {
    thread::spawn(move || {
        // The phones connected, each since when.
        let mut since: HashMap<String, Instant> = HashMap::new();
        loop {
            let phones = connected_phones().unwrap_or_else(|e| {
                debug!(%e, "cannot ask BlueZ for the phones connected");
                Vec::new()
            });
            since.retain(|phone, _| phones.contains(phone));
            let mut wait = SOON;
            if current().is_none() && !core.busy() {
                let soon = phones.iter().any(|phone| {
                    let first = since.entry(phone.clone()).or_insert_with(Instant::now);
                    first.elapsed() < SOON_FOR
                });
                if !soon {
                    wait = LATER;
                }
                for phone in &phones {
                    match join(phone) {
                        Ok(()) => {
                            use_internet(phone, internet.load(Ordering::Relaxed));
                            info!("joined the phone's connection over Bluetooth");
                            break;
                        }
                        Err(e) => debug!(%e, "the phone does not share its connection"),
                    }
                }
            }
            thread::sleep(wait);
        }
    });
}

/// Joins the phone at this Bluetooth address, as NetworkManager's connection
/// for it does, and waits for an address there.
fn join(phone: &str) -> Result<(), String> {
    let output = Command::new("nmcli")
        .args(["-w", "30", "device", "connect", phone])
        .output()
        .map_err(|e| format!("nmcli: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let error = String::from_utf8_lossy(&output.stderr);
    Err(error.lines().next().unwrap_or("nmcli failed").into())
}

/// Lets the Pi reach the internet through the phone that is joined, as an
/// update needs, or no more.
pub fn follow_internet(wanted: bool) {
    if current().is_none() {
        return;
    }
    for phone in connected_phones().unwrap_or_default() {
        use_internet(&phone, wanted);
    }
}

/// Unless wanted, the Pi's own traffic, such as system updates, stays off the
/// phone's mobile data: only the phone's network is reached through it. When
/// wanted, a home Wi-Fi still comes first. For this connection alone, not in
/// what NetworkManager saved for the phone.
fn use_internet(phone: &str, wanted: bool) {
    let never = if wanted { "no" } else { "yes" };
    let output = Command::new("nmcli")
        .args(["device", "modify", phone, "ipv4.never-default", never])
        .args(["ipv6.never-default", never])
        .output();
    match output {
        Ok(output) if output.status.success() => {
            info!(wanted, "the phone's internet, for updates");
        }
        _ if wanted => warn!("the phone's internet cannot be used for updates"),
        _ => warn!("the Pi may use the phone's mobile data while it is connected"),
    }
}

/// The paired phones connected over Bluetooth that can share their connection,
/// by address, as "00:11:22:33:44:55".
fn connected_phones() -> zbus::Result<Vec<String>> {
    let connection = Connection::system()?;
    let objects = ObjectManagerProxy::new(&connection, "org.bluez", "/")?.get_managed_objects()?;
    Ok(objects
        .into_values()
        .filter_map(|mut interfaces| interfaces.remove("org.bluez.Device1"))
        .filter_map(|device| sharing_phone(&device))
        .collect())
}

/// The address of a BlueZ device, if it is a paired phone that is connected
/// and can share its connection.
fn sharing_phone(device: &HashMap<String, OwnedValue>) -> Option<String> {
    let is = |name: &str| {
        device
            .get(name)
            .and_then(|value| bool::try_from(value).ok())
    };
    if is("Paired") != Some(true) || is("Connected") != Some(true) {
        return None;
    }
    let services = Vec::<String>::try_from(device.get("UUIDs")?.try_clone().ok()?).ok()?;
    if !services.iter().any(|uuid| uuid == NETWORK_ACCESS_POINT) {
        return None;
    }
    let address: &str = device.get("Address")?.try_into().ok()?;
    Some(address.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::Value;

    #[test]
    fn only_the_phones_network_reaches_the_page() {
        let link = Link::new([192, 168, 44, 2], [255, 255, 255, 0]);
        assert!(link.has(Ipv4Addr::new(192, 168, 44, 1)));
        for other in [[192, 168, 45, 1], [10, 42, 0, 113], [192, 168, 1, 20]] {
            assert!(!link.has(other.into()), "{other:?}");
        }
        assert!(Link::fixed("127.0.0.1:8080".parse().unwrap()).has([192, 168, 1, 20].into()));
    }

    #[test]
    fn a_phone_is_tried_only_while_paired_connected_and_able_to_share() {
        let phone = |paired: bool, connected: bool, service: &str| {
            let value = |value: Value| value.try_to_owned().unwrap();
            HashMap::from([
                ("Paired".to_string(), value(paired.into())),
                ("Connected".to_string(), value(connected.into())),
                ("UUIDs".to_string(), value(vec![service].into())),
                ("Address".to_string(), value("00:11:22:33:44:55".into())),
            ])
        };
        assert_eq!(
            sharing_phone(&phone(true, true, NETWORK_ACCESS_POINT)).as_deref(),
            Some("00:11:22:33:44:55")
        );
        for other in [
            phone(false, true, NETWORK_ACCESS_POINT),
            phone(true, false, NETWORK_ACCESS_POINT),
            // A speaker.
            phone(true, true, "0000110b-0000-1000-8000-00805f9b34fb"),
            HashMap::new(),
        ] {
            assert_eq!(sharing_phone(&other), None);
        }
    }
}
