//! The services phones connect to: the Android Auto wireless service, whose
//! handshake sends a phone to the hotspot, the headset service while
//! bluez-alsa does not run, and wireless CarPlay's iAP2 services.

use std::collections::HashMap;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::bluez::device_alias;
use super::rfcomm::local_address;
use super::Shared;
use crate::services::android_auto::wireless;
use crate::services::carplay::{self, Accessory, OnHotspot};
use crate::services::wifi;
use tracing::{debug, info, warn};
use zbus::zvariant::{OwnedFd, OwnedObjectPath, OwnedValue};

/// Once wireless mode is on, phones are called this long before the hotspot
/// is up, as the call and the hotspot both take seconds; a phone's setup waits
/// as long for the hotspot before sending it there.
pub(super) const HOTSPOT_WAIT: Duration = Duration::from_secs(15);

/// How long a phone setting up wireless Android Auto is shown joining the
/// hotspot. No phone is called meanwhile: a call could restart its setup.
pub(super) const JOINING_TIME: Duration = Duration::from_secs(30);

/// The Android Auto wireless service: a phone's Android Auto connects here.
pub(super) struct WirelessProfile(pub(super) Arc<Mutex<Shared>>, pub(super) wifi::HotspotWatch);

#[zbus::interface(name = "org.bluez.Profile1")]
impl WirelessProfile {
    fn release(&self) {}

    async fn new_connection(
        &self,
        device: OwnedObjectPath,
        fd: OwnedFd,
        _properties: HashMap<String, OwnedValue>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) {
        let link = UnixStream::from(std::os::fd::OwnedFd::from(fd));
        let cancel = match link.try_clone() {
            Ok(socket) => socket,
            Err(e) => {
                warn!(%e, "could not track the Android Auto setup connection");
                return;
            }
        };
        let Some(id) = self.0.lock().unwrap().open_setup(cancel) else {
            return;
        };
        let name = device_alias(connection, &device)
            .await
            .unwrap_or_else(|_| device.to_string());
        let (shared, hotspot) = (self.0.clone(), self.1.clone());
        let spawned = thread::Builder::new()
            .name("aa-wireless-setup".into())
            .spawn(move || setup(id, link, device, name, shared, hotspot));
        if let Err(e) = spawned {
            self.0.lock().unwrap().finish_setup(id);
            warn!(%e, "could not start the wireless setup");
        }
    }

    fn request_disconnection(&self, _device: OwnedObjectPath) {}
}

/// Sends a phone to the hotspot: it then opens the session over Wi-Fi.
pub(super) fn setup(
    id: u64,
    mut link: UnixStream,
    device: OwnedObjectPath,
    phone: String,
    shared: Arc<Mutex<Shared>>,
    hotspot: wifi::HotspotWatch,
) {
    {
        let mut shared = shared.lock().unwrap();
        if !shared.setup_active(id) {
            return;
        }
        if shared.turned_away.contains(&device) {
            shared.finish_setup(id);
            info!(%phone, "the phone's Android Auto turned away: disconnected from the menu");
            return;
        }
        info!(%phone, "the phone's Android Auto connected over Bluetooth");
        shared.joining = Some((phone.clone(), Instant::now() + JOINING_TIME));
    }
    // A phone called while the hotspot was starting waits for it here.
    let started = Instant::now();
    let up = hotspot.wait_while(HOTSPOT_WAIT, || shared.lock().unwrap().setup_active(id));
    let waited_ms = started.elapsed().as_millis() as u64;
    let result = if up {
        hotspot.details()
    } else {
        Err(format!(
            "the hotspot was not up within {} s",
            HOTSPOT_WAIT.as_secs()
        ))
    };
    let result = result
        .and_then(|hotspot| wireless::handshake(&mut link, &hotspot).map_err(|e| e.to_string()));
    let mut shared = shared.lock().unwrap();
    if !shared.finish_setup(id) {
        return;
    }
    match result {
        Ok(()) => {
            info!(
                %phone,
                waited_ms,
                "wireless Android Auto: the phone has the hotspot's details"
            );
            shared.joining = Some((phone, Instant::now() + JOINING_TIME));
            shared.last_setup = Some(device);
        }
        Err(e) => {
            warn!(%e, %phone, "wireless Android Auto setup failed");
            // Calls resume, unless another phone is setting up.
            shared.joining.take_if(|(name, _)| *name == phone);
        }
    }
}

/// The headset service, offered only while bluez-alsa does not run. Being
/// called as a headset makes a phone's Android Auto look for the wireless
/// service; the connection itself is not needed, and closing it keeps calls on
/// the phone. While bluez-alsa runs, phones are called on their hands-free
/// service instead, and no headset is offered beside it, so that the phone
/// knows the car only as a hands-free device.
pub(super) struct HeadsetProfile;

#[zbus::interface(name = "org.bluez.Profile1")]
impl HeadsetProfile {
    fn release(&self) {}

    fn new_connection(
        &self,
        device: OwnedObjectPath,
        fd: OwnedFd,
        _properties: HashMap<String, OwnedValue>,
    ) {
        debug!(%device, "headset connection with a phone");
        drop(fd);
    }

    fn request_disconnection(&self, _device: OwnedObjectPath) {}
}

/// Wireless CarPlay's start: an iPhone's iAP2, over a link it opened with one
/// of NavBridge's services or NavBridge with its own, as `service` says.
pub(super) struct CarPlayProfile {
    pub(super) shared: Arc<Mutex<Shared>>,
    pub(super) accessory: Arc<Accessory>,
    pub(super) hotspot: wifi::HotspotWatch,
    pub(super) service: &'static str,
}

#[zbus::interface(name = "org.bluez.Profile1")]
impl CarPlayProfile {
    fn release(&self) {}

    async fn new_connection(
        &self,
        device: OwnedObjectPath,
        fd: OwnedFd,
        _properties: HashMap<String, OwnedValue>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) {
        let Some(generation) = self.accessory.wireless_generation(device.as_str()) else {
            return;
        };
        let name = device_alias(connection, &device)
            .await
            .unwrap_or_else(|_| device.to_string());
        {
            let mut shared = self.shared.lock().unwrap();
            if shared.turned_away.contains(&device) {
                info!(phone = %name, "the iPhone's iAP2 turned away: disconnected from the menu");
                return;
            }
            info!(phone = %name, service = self.service, "the iPhone's iAP2 connected over Bluetooth");
            shared.joining = Some((name.clone(), Instant::now() + JOINING_TIME));
        }
        let socket = std::os::fd::OwnedFd::from(fd);
        let bluetooth = local_address(&socket);
        let link = UnixStream::from(socket);
        // Kept, so that wireless mode's end can close it.
        let number = match link.try_clone() {
            Ok(kept) => Some(self.shared.lock().unwrap().open_iap2(device.clone(), kept)),
            Err(e) => {
                warn!(%e, phone = %name, "CarPlay: the iAP2 link cannot be closed with wireless mode");
                None
            }
        };
        let (accessory, shared, watch) = (
            self.accessory.clone(),
            self.shared.clone(),
            self.hotspot.clone(),
        );
        // An Android phone that takes the projection from now on holds this
        // iPhone's session; one that took it before does not.
        let born = accessory.carplay_gave();
        let spawned = thread::Builder::new()
            .name("carplay-iap2".into())
            .spawn(move || {
                let hotspot = OnHotspot {
                    accessory: &accessory,
                    generation,
                    watch: &watch,
                    wait: HOTSPOT_WAIT,
                    bluetooth,
                    born,
                    iphone: device.to_string(),
                };
                let result = match bluetooth {
                    Some(bluetooth) => {
                        carplay::bluetooth::serve(&accessory, link, &name, bluetooth, &hotspot)
                    }
                    None => Err("the link has no Bluetooth address".into()),
                };
                match result {
                    Ok(()) => info!(phone = %name, "CarPlay: the iAP2 link closed"),
                    Err(e) => warn!(%e, phone = %name, "CarPlay over Bluetooth ended"),
                }
                // Calls resume, unless another phone is setting up.
                let mut shared = shared.lock().unwrap();
                if let Some(number) = number {
                    shared.iap2_links.remove(&number);
                }
                shared.joining.take_if(|(phone, _)| *phone == name);
            });
        if let Err(e) = spawned {
            warn!(%e, "could not start CarPlay over Bluetooth");
        }
    }

    fn request_disconnection(&self, _device: OwnedObjectPath) {}
}
