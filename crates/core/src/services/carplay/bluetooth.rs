//! Wireless CarPlay's start over Bluetooth: an iPhone's iAP2, on the RFCOMM
//! link it opened with NavBridge's iAP2 service, or NavBridge with its own.
//! The link comes up, the MFi coprocessor proves the accessory, the accessory
//! identifies itself, the iPhone gets the hotspot's network, and, once it says
//! wireless CarPlay is available, CarPlayStartSession sends it to the car's
//! receiver. A display change also requests a new session on this link. While
//! the iPhone asks for the car's position, it gets the GNSS receiver's
//! sentences as they come. Every step is logged, and so is whatever the
//! iPhone sends after them.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use super::iap2::accessory::{Controller, Hotspot, Note};
use super::iap2::control::Reassembler;
use super::iap2::delivery::{Event, Link};
use super::iap2::link::Synchronization;
use super::iap2::CONTROL_SESSION;
use super::location;
use super::mfi::{Coprocessor, I2cRegisters};
use super::Accessory;
use tracing::{debug, info, warn};

/// How long a read waits before the link's timers run.
pub(super) const POLL: Duration = Duration::from_millis(20);

/// Makes a read on `stream` wait up to POLL. BlueZ hands the socket over
/// non-blocking, where the timeout never waits and the loop spins.
pub(super) fn wait_on_reads(stream: &UnixStream) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(POLL))
}

/// Runs iAP2 with the iPhone `phone` over `stream` until either side closes
/// it. `bluetooth` is the adapter's address, as written; `hotspot` gives the
/// hotspot's network and the receiver once they are up. An error ends the
/// link.
pub fn serve(
    accessory: &Accessory,
    mut stream: UnixStream,
    phone: &str,
    bluetooth: [u8; 6],
    hotspot: &impl Hotspot,
) -> Result<(), String> {
    let config = &accessory.config;
    let coprocessor = I2cRegisters::probe(&config.mfi_bus, &config.mfi_addresses())
        .and_then(|(registers, _)| Coprocessor::new(registers))
        .map_err(|e| format!("MFi coprocessor: {e}"))?;
    // As for Android Auto: the position is offered if a receiver is connected
    // when the iPhone connects, and the speed if the I-Bus is read then.
    let mut controller = Controller::new(
        coprocessor,
        accessory.identity.clone(),
        bluetooth,
        accessory.location.offer(),
    );
    wait_on_reads(&stream).map_err(|e| e.to_string())?;
    let mut link = Link::new(Synchronization::accessory(), Instant::now());
    let mut control = Reassembler::default();
    let mut buffer = vec![0u8; 4096];
    // The last sentence of the car's position looked at, and how many went
    // since the iPhone last asked for them.
    let (mut seen, mut sent) = (accessory.location.latest(), 0u64);
    // Whether the I-Bus's speed went to the iPhone since it last asked.
    let mut ibus_speed = false;
    loop {
        let output = link.output();
        if !output.is_empty() {
            stream
                .write_all(&output)
                .map_err(|e| format!("write: {e}"))?;
        }
        let read = match stream.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(read) => read,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                0
            }
            Err(e) => return Err(format!("read: {e}")),
        };
        let now = Instant::now();
        for event in link.receive(&buffer[..read], now)? {
            match event {
                Event::Up(limits) => info!(
                    %phone,
                    max_packet_length = limits.max_packet_length,
                    max_outstanding = limits.max_outstanding,
                    "CarPlay: iAP2 link up over Bluetooth"
                ),
                Event::Data {
                    session: CONTROL_SESSION,
                    data,
                } => {
                    for message in control.push(&data) {
                        let message = match message {
                            Ok(message) => message,
                            Err(e) => {
                                warn!(%e, %phone, "CarPlay: unreadable control message");
                                continue;
                            }
                        };
                        let (reply, note) = controller
                            .handle(&message, hotspot)
                            .map_err(|e| format!("MFi coprocessor: {e}"))?;
                        if matches!(note, Note::LocationStarted(_) | Note::LocationStopped) {
                            if sent > 0 {
                                info!(%phone, sentences = sent, "CarPlay: the car's position went to the iPhone");
                            }
                            sent = 0;
                            ibus_speed = false;
                        }
                        log(phone, note);
                        if let Some(reply) = reply {
                            link.send(CONTROL_SESSION, reply.encode(), now);
                        }
                    }
                }
                Event::Data { session, data } => debug!(
                    %phone,
                    session,
                    bytes = data.len(),
                    "CarPlay: data on another iAP2 session"
                ),
            }
        }
        // The car's position, as the iPhone asked for it.
        if controller.wants_location() {
            let (sentences, latest) = accessory.location.since(seen);
            for sentence in sentences {
                if let Some(message) = controller.location(&sentence) {
                    if sent == 0 {
                        info!(%phone, %sentence, "CarPlay: the iPhone gets the car's position");
                    }
                    if !ibus_speed && location::kind(&sentence) == Some(location::VEHICLE_SPEED) {
                        ibus_speed = true;
                        info!(%phone, %sentence, "CarPlay: the iPhone gets the I-Bus's speed, without the receiver's");
                    }
                    sent += 1;
                    link.send(CONTROL_SESSION, message.encode(), now);
                }
            }
            seen = latest;
        } else {
            seen = accessory.location.latest();
        }
        // A display restart or a start the iPhone requested during teardown.
        if let Some((reply, note)) = controller.poll(hotspot) {
            log(phone, note);
            if let Some(reply) = reply {
                link.send(CONTROL_SESSION, reply.encode(), now);
            }
        }
        link.poll(now)?;
    }
}

fn log(phone: &str, note: Note) {
    match note {
        Note::CertificateSent => info!(%phone, "CarPlay: the iPhone has the MFi certificate"),
        Note::ChallengeSigned => {
            info!(%phone, "CarPlay: the MFi coprocessor signed the iPhone's challenge")
        }
        Note::Authenticated => info!(%phone, "CarPlay: the iPhone accepted the MFi authentication"),
        Note::AuthenticationFailed => {
            warn!(%phone, "CarPlay: the iPhone refused the MFi authentication")
        }
        Note::IdentificationSent => info!(%phone, "CarPlay: identification sent"),
        Note::Identified => info!(%phone, "CarPlay: the iPhone accepted the identification"),
        Note::IdentificationRejected(parameters) => warn!(
            %phone,
            rejected = %parameters.join(", "),
            "CarPlay: the iPhone rejected the identification"
        ),
        Note::IdentificationResent(parameters) => warn!(
            %phone,
            rejected = %parameters.join(", "),
            "CarPlay: the iPhone refused the car's position; identification sent again without it"
        ),
        Note::LocationStarted(kinds) if kinds.is_empty() => info!(
            %phone,
            "CarPlay: the iPhone asks for the car's position, in none of the sentences the car offers"
        ),
        Note::LocationStarted(kinds) => info!(
            %phone,
            sentences = %kinds.join(", "),
            "CarPlay: the iPhone asks for the car's position"
        ),
        Note::LocationStopped => {
            info!(%phone, "CarPlay: the iPhone no longer asks for the car's position")
        }
        Note::WifiSent { ssid, channel } => {
            info!(%phone, %ssid, channel, "CarPlay: the iPhone has the hotspot's network")
        }
        Note::WifiUnavailable(e) => {
            warn!(%phone, %e, "CarPlay: the iPhone asked for the hotspot, which is not up")
        }
        Note::SessionStarted {
            address,
            port,
            again: false,
            ..
        } => info!(
            %phone,
            %address,
            port,
            "CarPlay: CarPlayStartSession sent the iPhone to the receiver"
        ),
        Note::SessionStarted {
            address,
            port,
            again: true,
            display_change,
        } => info!(
            %phone,
            %address,
            port,
            display_change,
            "CarPlay: the last session ended; CarPlayStartSession sent the iPhone to the receiver again"
        ),
        Note::SessionUnavailable(e) => warn!(
            %phone,
            %e,
            "CarPlay: wireless CarPlay is available, but the receiver is not"
        ),
        Note::SessionWaits => info!(
            %phone,
            "CarPlay: the iPhone asks for a session while one still runs at the receiver; it starts once that ends"
        ),
        Note::SessionStarting => debug!(%phone, "CarPlay: display restart already sent"),
        Note::SessionHeld => info!(
            %phone,
            "CarPlay: an Android phone took the projection; the iPhone's session starts once it leaves"
        ),
        Note::Other(message) => info!(%phone, %message, "CarPlay: message from the iPhone"),
    }
}
