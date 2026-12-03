//! The pairing agent BlueZ asks when a phone pairs. While the CD changer
//! menu's Pair phone is open, it accepts any phone, whatever the pairing
//! method, without a code to compare: the car's screen cannot show one, and
//! pairing only opens for 2 minutes at a press. It trusts the phone at once,
//! so that its services connect as soon as it has paired. Otherwise it
//! refuses; `bluetoothctl` on the Pi pairs phones with its own agent.

use std::sync::{Arc, Mutex};

use super::bluez::{device_alias, trust, Refusal};
use super::Shared;
use tracing::{debug, info, warn};
use zbus::zvariant::OwnedObjectPath;

pub(super) struct Agent(pub(super) Arc<Mutex<Shared>>);

impl Agent {
    /// Whether a phone may pair now, which the log says either way.
    fn allow(&self, phone: &str, method: &str) -> Result<(), Refusal> {
        if self.0.lock().unwrap().pairing() {
            info!(%phone, method, "Bluetooth pairing accepted: Pair phone is open");
            Ok(())
        } else {
            info!(%phone, method, "Bluetooth pairing refused: Pair phone is not open");
            Err(Refusal::Rejected("pairing is not open on NavBridge".into()))
        }
    }
}

async fn name(connection: &zbus::Connection, device: &OwnedObjectPath) -> String {
    device_alias(connection, device)
        .await
        .unwrap_or_else(|_| device.to_string())
}

/// Trusted before the pairing ends: a phone connects its services the moment
/// it has paired, and BlueZ asks this agent to authorize those of a phone that
/// is not trusted.
async fn trust_phone(connection: &zbus::Connection, device: &OwnedObjectPath, phone: &str) {
    match trust(connection, device).await {
        Ok(()) => info!(%phone, "Bluetooth phone trusted as it pairs"),
        Err(e) => warn!(%e, %phone, "Bluetooth phone not trusted before pairing ends"),
    }
}

#[zbus::interface(name = "org.bluez.Agent1")]
impl Agent {
    fn release(&self) {}

    /// Numeric comparison: the phone shows the code, nobody compares it.
    async fn request_confirmation(
        &self,
        device: OwnedObjectPath,
        passkey: u32,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> Result<(), Refusal> {
        let phone = name(connection, &device).await;
        self.allow(&phone, &format!("code {passkey:06}"))?;
        trust_phone(connection, &device, &phone).await;
        Ok(())
    }

    /// Pairing without a code ("just works").
    async fn request_authorization(
        &self,
        device: OwnedObjectPath,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> Result<(), Refusal> {
        let phone = name(connection, &device).await;
        self.allow(&phone, "no code")?;
        trust_phone(connection, &device, &phone).await;
        Ok(())
    }

    /// Legacy pairing, from before Bluetooth 2.1: the phone asks for 0000.
    async fn request_pin_code(
        &self,
        device: OwnedObjectPath,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> Result<String, Refusal> {
        let phone = name(connection, &device).await;
        self.allow(&phone, "PIN 0000")?;
        trust_phone(connection, &device, &phone).await;
        Ok("0000".into())
    }

    async fn display_pin_code(
        &self,
        device: OwnedObjectPath,
        pincode: String,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> Result<(), Refusal> {
        let phone = name(connection, &device).await;
        self.allow(&phone, &format!("PIN {pincode}"))?;
        trust_phone(connection, &device, &phone).await;
        Ok(())
    }

    /// A phone that shows a passkey to type in, which nobody can here.
    async fn request_passkey(
        &self,
        device: OwnedObjectPath,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> Result<u32, Refusal> {
        let phone = name(connection, &device).await;
        self.allow(&phone, "passkey 000000")?;
        trust_phone(connection, &device, &phone).await;
        Ok(0)
    }

    fn display_passkey(&self, device: OwnedObjectPath, passkey: u32, entered: u16) {
        debug!(%device, passkey, entered, "Bluetooth passkey shown");
    }

    /// The services of a phone that is not trusted: accepted, and the phone
    /// trusted, while Pair phone is open, as a phone may connect them before
    /// its pairing ends.
    async fn authorize_service(
        &self,
        device: OwnedObjectPath,
        uuid: String,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> Result<(), Refusal> {
        let phone = name(connection, &device).await;
        if self.0.lock().unwrap().pairing() {
            info!(%phone, %uuid, "Bluetooth service accepted: Pair phone is open");
            trust_phone(connection, &device, &phone).await;
            return Ok(());
        }
        info!(%phone, %uuid, "Bluetooth service refused: the phone is not trusted");
        Err(Refusal::Rejected("not a NavBridge service".into()))
    }

    fn cancel(&self) {
        info!("Bluetooth pairing cancelled before it ended");
    }
}
