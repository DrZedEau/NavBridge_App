//! BlueZ over D-Bus: the adapter, devices, and the agent and profile managers,
//! the services NavBridge registers with them, and the phones BlueZ knows.

use std::collections::HashMap;
use std::thread;
use std::time::Instant;

use super::rfcomm::{free_channel, listened};
use super::Phone;
use crate::services::android_auto::wireless;
use crate::services::carplay::{CARPLAY_UUID, IAP2_ACCESSORY_UUID, IAP2_DEVICE_UUID};
use tracing::{debug, info, warn};
use zbus::blocking::Connection;
use zbus::proxy::CacheProperties;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

pub(super) const AGENT: &str = "/org/navbridge/agent";

pub(super) const WIRELESS_PROFILE: &str = "/org/navbridge/wireless";

pub(super) const HEADSET_PROFILE: &str = "/org/navbridge/headset";

/// Wireless CarPlay's: the accessory's iAP2 service, the CarPlay one beside
/// it, and the iPhone's own iAP2 service, which NavBridge calls.
pub(super) const IAP2_PROFILE: &str = "/org/navbridge/iap2";

pub(super) const CARPLAY_PROFILE: &str = "/org/navbridge/carplay";

pub(super) const IAP2_CLIENT_PROFILE: &str = "/org/navbridge/iap2_client";

/// A headset: the role NavBridge takes to call a phone while bluez-alsa does
/// not run.
pub(super) const HEADSET_UUID: &str = "00001108-0000-1000-8000-00805f9b34fb";

/// The phone's side of a headset or hands-free connection.
pub(super) const HEADSET_GATEWAY_UUID: &str = "00001112-0000-1000-8000-00805f9b34fb";

/// The phone's side of a hands-free connection: NavBridge calls phones there
/// while bluez-alsa runs, and the connection stays open for calls.
pub(super) const HANDS_FREE_GATEWAY_UUID: &str = "0000111f-0000-1000-8000-00805f9b34fb";

/// bluez-alsa's name on the system bus: it takes calls as a hands-free device.
pub(super) const HANDS_FREE_SERVICE: &str = "org.bluealsa";

#[zbus::proxy(
    interface = "org.bluez.Adapter1",
    default_service = "org.bluez",
    default_path = "/org/bluez/hci0",
    gen_async = false,
    blocking_name = "Adapter1ProxyBlocking"
)]
pub(super) trait Adapter1 {
    #[zbus(property)]
    fn address(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn powered(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn set_powered(&self, value: bool) -> zbus::Result<()>;
    #[zbus(property)]
    fn alias(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn set_alias(&self, value: &str) -> zbus::Result<()>;
    #[zbus(property)]
    fn discoverable(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn set_discoverable(&self, value: bool) -> zbus::Result<()>;
    #[zbus(property)]
    fn discoverable_timeout(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn set_discoverable_timeout(&self, value: u32) -> zbus::Result<()>;
    #[zbus(property)]
    fn pairable(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn set_pairable(&self, value: bool) -> zbus::Result<()>;
    #[zbus(property)]
    fn pairable_timeout(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn set_pairable_timeout(&self, value: u32) -> zbus::Result<()>;
    /// Unpairs a device and drops it, its connections first.
    fn remove_device(&self, device: &zbus::zvariant::ObjectPath<'_>) -> zbus::Result<()>;
}

#[zbus::proxy(interface = "org.bluez.Device1", default_service = "org.bluez")]
pub(super) trait Device1 {
    fn connect_profile(&self, uuid: &str) -> zbus::Result<()>;
    fn disconnect(&self) -> zbus::Result<()>;
    #[zbus(property)]
    fn alias(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn paired(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn trusted(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn set_trusted(&self, value: bool) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "org.bluez.AgentManager1",
    default_service = "org.bluez",
    default_path = "/org/bluez",
    gen_async = false,
    blocking_name = "AgentManager1ProxyBlocking"
)]
pub(super) trait AgentManager1 {
    fn register_agent(&self, agent: &ObjectPath<'_>, capability: &str) -> zbus::Result<()>;
    fn request_default_agent(&self, agent: &ObjectPath<'_>) -> zbus::Result<()>;
    fn unregister_agent(&self, agent: &ObjectPath<'_>) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "org.bluez.ProfileManager1",
    default_service = "org.bluez",
    default_path = "/org/bluez",
    gen_async = false,
    blocking_name = "ProfileManager1ProxyBlocking"
)]
pub(super) trait ProfileManager1 {
    fn register_profile(
        &self,
        profile: &ObjectPath<'_>,
        uuid: &str,
        options: HashMap<&str, Value<'_>>,
    ) -> zbus::Result<()>;
    fn unregister_profile(&self, profile: &ObjectPath<'_>) -> zbus::Result<()>;
}

/// The answer BlueZ passes on to a phone whose request NavBridge refuses.
#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.bluez.Error")]
pub(super) enum Refusal {
    Rejected(String),
}

/// The adapter's address while bluez-alsa runs to take calls on it, for
/// Android Auto to send the phone's calls there; none without BlueZ, an
/// adapter or bluez-alsa.
pub fn hands_free_address() -> Option<String> {
    let connection = Connection::system().ok()?;
    if !hands_free_runs(&connection) {
        return None;
    }
    adapter(&connection).ok()?.address().ok()
}

/// Whether bluez-alsa runs, to take calls as a hands-free device.
pub(super) fn hands_free_runs(connection: &Connection) -> bool {
    let runs = || {
        let bus = zbus::blocking::fdo::DBusProxy::new(connection).ok()?;
        let name = zbus::names::BusName::try_from(HANDS_FREE_SERVICE).ok()?;
        bus.name_has_owner(name).ok()
    };
    runs().unwrap_or(false)
}

/// Whether BlueZ has paired with the phone at `address`, as "64:9D:38:E1:B6:24".
pub fn paired(address: &str) -> bool {
    if bluetooth_address(address).is_none() {
        return false;
    }
    let path = device_path(address);
    let device = Connection::system().and_then(|connection| {
        Device1ProxyBlocking::builder(&connection)
            .path(path)?
            .cache_properties(CacheProperties::No)
            .build()
    });
    device.and_then(|device| device.paired()).unwrap_or(false)
}

/// Opens the hands-free connection, for its calls, with the paired phone at
/// `address`, on a thread of its own, as a phone may take seconds to answer.
/// A phone opens it itself on a pairing it has taken calls on before, but not
/// always on a new one; one already open, or that the phone is opening, stays
/// as it is.
pub fn connect_hands_free(address: &str) {
    if bluetooth_address(address).is_none() {
        return;
    }
    let (phone, path) = (address.to_uppercase(), device_path(address));
    let spawned = thread::Builder::new()
        .name("hands-free".into())
        .spawn(move || {
            let started = Instant::now();
            let opened = Connection::system().and_then(|connection| {
                Device1ProxyBlocking::builder(&connection)
                    .path(path)?
                    .cache_properties(CacheProperties::No)
                    .build()?
                    .connect_profile(HANDS_FREE_GATEWAY_UUID)
            });
            match opened {
                Ok(()) => info!(
                    %phone,
                    ms = started.elapsed().as_millis() as u64,
                    "opened the phone's hands-free connection for calls"
                ),
                Err(zbus::Error::MethodError(name, _, _)) if already_open(name.as_str()) => {
                    debug!(%phone, %name, "the phone's hands-free connection is open")
                }
                Err(e) => {
                    warn!(%phone, %e, "could not open the phone's hands-free connection")
                }
            }
        });
    if let Err(e) = spawned {
        warn!(%e, "could not open the phone's hands-free connection");
    }
}

/// BlueZ's answer for a connection already open, or opening from the other
/// side.
pub(super) fn already_open(error: &str) -> bool {
    matches!(
        error,
        "org.bluez.Error.AlreadyConnected" | "org.bluez.Error.InProgress"
    )
}

/// BlueZ's object for the device at `address`, as "64:9D:38:E1:B6:24".
pub(super) fn device_path(address: &str) -> String {
    format!(
        "/org/bluez/hci0/dev_{}",
        address.to_uppercase().replace(':', "_")
    )
}

pub(super) fn adapter(connection: &Connection) -> zbus::Result<Adapter1ProxyBlocking<'static>> {
    Adapter1ProxyBlocking::builder(connection)
        .cache_properties(CacheProperties::No)
        .build()
}

/// A profile's registration options: only paired phones, over an encrypted
/// link.
fn options(name: &'static str) -> HashMap<&'static str, Value<'static>> {
    HashMap::from([
        ("Name", Value::from(name)),
        ("RequireAuthentication", Value::from(true)),
        ("RequireAuthorization", Value::from(false)),
    ])
}

/// Registers the agent and the profiles with BlueZ, replacing an earlier
/// registration: Android Auto's, with `headset` the headset's, and with
/// `carplay` wireless CarPlay's, whose failure only stops CarPlay. Returns the
/// RFCOMM channel of the Android Auto wireless service: one the kernel finds
/// free, as BlueZ's own services hold some. Its SIM access service holds 8,
/// the channel wireless dongles use.
pub(super) fn register_services(
    connection: &Connection,
    carplay: bool,
    headset: bool,
) -> zbus::Result<u8> {
    let _ = unregister_services(connection);
    let address = adapter(connection)?.address()?;
    let device = bluetooth_address(&address)
        .ok_or_else(|| zbus::Error::Failure(format!("unexpected adapter address {address}")))?;
    let channel = free_channel(device)
        .map_err(|e| zbus::Error::Failure(format!("no free RFCOMM channel: {e}")))?;
    let profiles = ProfileManager1ProxyBlocking::new(connection)?;
    let mut android_auto = options("Android Auto Wireless");
    android_auto.insert("Role", Value::from("server"));
    android_auto.insert("Channel", Value::from(u16::from(channel)));
    profiles.register_profile(
        &ObjectPath::try_from(WIRELESS_PROFILE)?,
        wireless::SERVICE_UUID,
        android_auto,
    )?;
    // BlueZ only logs a channel it cannot listen on, and phones would then
    // reach whatever holds it.
    if !listened(device, channel) {
        return Err(zbus::Error::Failure(format!(
            "BlueZ is not listening on RFCOMM channel {channel}"
        )));
    }
    if headset {
        offer_headset(connection, true)?;
    }
    if carplay {
        let registered = (|| -> zbus::Result<()> {
            for (path, uuid, name) in [
                (IAP2_PROFILE, IAP2_ACCESSORY_UUID, "Wireless iAP"),
                (CARPLAY_PROFILE, CARPLAY_UUID, "CarPlay"),
            ] {
                let channel = free_channel(device)
                    .map_err(|e| zbus::Error::Failure(format!("no free RFCOMM channel: {e}")))?;
                let mut service = options(name);
                service.insert("Role", Value::from("server"));
                service.insert("Channel", Value::from(u16::from(channel)));
                profiles.register_profile(&ObjectPath::try_from(path)?, uuid, service)?;
            }
            let mut client = options("Wireless iAP");
            client.insert("Role", Value::from("client"));
            profiles.register_profile(
                &ObjectPath::try_from(IAP2_CLIENT_PROFILE)?,
                IAP2_DEVICE_UUID,
                client,
            )
        })();
        match registered {
            Ok(()) => info!("Bluetooth offers wireless CarPlay"),
            Err(e) => warn!(%e, "Bluetooth setup for wireless CarPlay failed"),
        }
    }
    register_agent(connection)?;
    Ok(channel)
}

/// Offers the headset service, to call phones as a headset, or withdraws it.
/// It is offered only while bluez-alsa does not run: otherwise a phone knows
/// the car only as a hands-free device. Only used to call phones, so its own
/// listening channel does not matter.
pub(super) fn offer_headset(connection: &Connection, offered: bool) -> zbus::Result<()> {
    let profiles = ProfileManager1ProxyBlocking::new(connection)?;
    let path = ObjectPath::try_from(HEADSET_PROFILE)?;
    if offered {
        return tolerate_existing(profiles.register_profile(
            &path,
            HEADSET_UUID,
            options("Headset"),
        ));
    }
    match profiles.unregister_profile(&path) {
        Err(zbus::Error::MethodError(name, _, _))
            if name.as_str() == "org.bluez.Error.DoesNotExist" =>
        {
            Ok(())
        }
        other => other,
    }
}

/// Registers NavBridge's agent as BlueZ's default: it lets a phone that asks
/// pair only while Pair phone is open. bluetoothctl's agent answers for the
/// pairings bluetoothctl asks.
pub(super) fn register_agent(connection: &Connection) -> zbus::Result<()> {
    let agents = AgentManager1ProxyBlocking::new(connection)?;
    let agent = ObjectPath::try_from(AGENT)?;
    tolerate_existing(agents.register_agent(&agent, "DisplayYesNo"))?;
    agents.request_default_agent(&agent)
}

pub(super) fn unregister_agent(connection: &Connection) -> zbus::Result<()> {
    AgentManager1ProxyBlocking::new(connection)?.unregister_agent(&ObjectPath::try_from(AGENT)?)
}

/// The adapter's address as RFCOMM sockets take it, least significant byte
/// first: 2C:CF:67:E1:98:4D becomes 4D 98 E1 67 CF 2C.
pub(super) fn bluetooth_address(text: &str) -> Option<[u8; 6]> {
    let mut bytes = [0u8; 6];
    let mut parts = text.split(':');
    for byte in bytes.iter_mut().rev() {
        *byte = u8::from_str_radix(parts.next()?, 16).ok()?;
    }
    parts.next().is_none().then_some(bytes)
}

pub(super) fn unregister_services(connection: &Connection) -> zbus::Result<()> {
    let agent = unregister_agent(connection);
    let profiles = ProfileManager1ProxyBlocking::new(connection)?;
    let wireless = profiles.unregister_profile(&ObjectPath::try_from(WIRELESS_PROFILE)?);
    // The headset's only while bluez-alsa does not run, CarPlay's only with
    // CarPlay on.
    for path in [
        HEADSET_PROFILE,
        IAP2_PROFILE,
        CARPLAY_PROFILE,
        IAP2_CLIENT_PROFILE,
    ] {
        let _ = profiles.unregister_profile(&ObjectPath::try_from(path)?);
    }
    agent.and(wireless)
}

/// Registering again what is still registered is fine.
pub(super) fn tolerate_existing(result: zbus::Result<()>) -> zbus::Result<()> {
    match result {
        Err(zbus::Error::MethodError(name, _, _))
            if name.as_str() == "org.bluez.Error.AlreadyExists" =>
        {
            Ok(())
        }
        other => other,
    }
}

/// Every device BlueZ knows, with its properties.
fn device_objects(
    connection: &Connection,
) -> zbus::Result<Vec<(OwnedObjectPath, HashMap<String, OwnedValue>)>> {
    let objects = zbus::blocking::fdo::ObjectManagerProxy::builder(connection)
        .destination("org.bluez")?
        .path("/")?
        .build()?
        .get_managed_objects()?;
    Ok(objects
        .into_iter()
        .filter_map(|(path, interfaces)| {
            let (_, device) = interfaces
                .into_iter()
                .find(|(name, _)| name.as_str() == "org.bluez.Device1")?;
            let device = device
                .into_iter()
                .map(|(name, value)| (name.to_string(), value))
                .collect();
            Some((path, device))
        })
        .collect())
}

/// A device BlueZ knows, phone or not, as pairing watches them.
pub(super) struct Device {
    pub(super) path: OwnedObjectPath,
    pub(super) name: String,
    pub(super) paired: bool,
    pub(super) connected: bool,
}

pub(super) fn devices(connection: &Connection) -> zbus::Result<Vec<Device>> {
    Ok(device_objects(connection)?
        .into_iter()
        .map(|(path, device)| Device {
            name: property(&device, "Alias").unwrap_or_else(|| path.to_string()),
            paired: property(&device, "Paired").unwrap_or(false),
            connected: property(&device, "Connected").unwrap_or(false),
            path,
        })
        .collect())
}

/// Paired devices that have a phone's side of a headset or hands-free
/// connection, by name.
pub(super) fn paired_phones(connection: &Connection) -> zbus::Result<Vec<Phone>> {
    let mut phones: Vec<_> = device_objects(connection)?
        .into_iter()
        .filter_map(|(path, device)| {
            let paired = property(&device, "Paired").unwrap_or(false);
            let uuids: Vec<String> = property(&device, "UUIDs").unwrap_or_default();
            let name = property(&device, "Alias").unwrap_or_else(|| "phone".to_string());
            let address = property(&device, "Address").unwrap_or_default();
            is_phone(paired, &uuids).then_some(Phone {
                iphone: uuids
                    .iter()
                    .any(|uuid| uuid.eq_ignore_ascii_case(IAP2_DEVICE_UUID)),
                path,
                address,
                name,
            })
        })
        .collect();
    phones.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(phones)
}

pub(super) fn property<T: TryFrom<OwnedValue>>(
    properties: &HashMap<String, OwnedValue>,
    name: &str,
) -> Option<T> {
    T::try_from(properties.get(name)?.try_clone().ok()?).ok()
}

pub(super) fn is_phone(paired: bool, uuids: &[String]) -> bool {
    paired
        && uuids.iter().any(|uuid| {
            uuid.eq_ignore_ascii_case(HEADSET_GATEWAY_UUID)
                || uuid.eq_ignore_ascii_case(HANDS_FREE_GATEWAY_UUID)
        })
}

pub(super) async fn device_alias(
    connection: &zbus::Connection,
    device: &OwnedObjectPath,
) -> zbus::Result<String> {
    Device1Proxy::builder(connection)
        .path(device.as_str())?
        .cache_properties(CacheProperties::No)
        .build()
        .await?
        .alias()
        .await
}

pub(super) async fn trust(
    connection: &zbus::Connection,
    device: &OwnedObjectPath,
) -> zbus::Result<()> {
    Device1Proxy::builder(connection)
        .path(device.as_str())?
        .cache_properties(CacheProperties::No)
        .build()
        .await?
        .set_trusted(true)
        .await
}
