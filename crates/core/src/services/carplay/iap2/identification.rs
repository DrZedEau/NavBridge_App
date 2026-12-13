//! Identification: once the accessory is authenticated, the iPhone asks who
//! it is (StartIdentification), and the accessory answers with
//! IdentificationInformation: its name, model, maker, serial number, firmware
//! and hardware versions, the messages it sends and those it takes, its power,
//! its languages, and its transport components. For wireless CarPlay those are
//! the Bluetooth link iAP2 starts on, with the adapter's address, and the
//! wireless CarPlay transport. A location component offers the car's position
//! as NMEA sentences: with a receiver, fix data (GGA) and the recommended
//! minimum (RMC), as LIVI offers them; with the I-Bus, the car's speed
//! (Apple's PASCD). The iPhone accepts it, or rejects it naming the parameters
//! it refuses: refused, the location component is left out of the next one.

use super::control::*;
use crate::services::carplay::location::Offer;

// IdentificationInformation's parameters.
pub const NAME: u16 = 0;
pub const MODEL_IDENTIFIER: u16 = 1;
pub const MANUFACTURER: u16 = 2;
pub const SERIAL_NUMBER: u16 = 3;
pub const FIRMWARE_VERSION: u16 = 4;
pub const HARDWARE_VERSION: u16 = 5;
pub const MESSAGES_SENT_BY_ACCESSORY: u16 = 6;
pub const MESSAGES_RECEIVED_FROM_DEVICE: u16 = 7;
pub const POWER_PROVIDING_CAPABILITY: u16 = 8;
pub const MAXIMUM_CURRENT_DRAWN_FROM_DEVICE: u16 = 9;
pub const CURRENT_LANGUAGE: u16 = 12;
pub const SUPPORTED_LANGUAGE: u16 = 13;
pub const BLUETOOTH_TRANSPORT_COMPONENT: u16 = 17;
pub const LOCATION_INFORMATION_COMPONENT: u16 = 22;
pub const WIRELESS_CARPLAY_TRANSPORT_COMPONENT: u16 = 24;

// A transport component's parameters.
const COMPONENT_IDENTIFIER: u16 = 0;
const COMPONENT_NAME: u16 = 1;
const SUPPORTS_IAP2_CONNECTION: u16 = 2;
const BLUETOOTH_MEDIA_ACCESS_CONTROL_ADDRESS: u16 = 3;
const SUPPORTS_CARPLAY: u16 = 4;

// The location component's sentences, besides its identifier and name.
pub const GLOBAL_POSITIONING_SYSTEM_FIX_DATA: u16 = 17;
pub const RECOMMENDED_MINIMUM_SPECIFIC_GPS_TRANSIT_DATA: u16 = 18;
pub const VEHICLE_SPEED_DATA: u16 = 20;

/// The components' identifiers, unique within the accessory.
pub const BLUETOOTH_COMPONENT: u16 = 1;
pub const WIRELESS_CARPLAY_COMPONENT: u16 = 2;
pub const LOCATION_COMPONENT: u16 = 3;

/// The accessory draws no power from the iPhone and gives it none.
const POWER_NONE: u8 = 0;

/// The messages the accessory sends once identified, and those it takes: as
/// LIVI declares them for wireless CarPlay, which iPhones accept, less those
/// that need a component not declared here (vehicle status, route guidance,
/// external accessory protocols), and less the location's, which
/// [`LOCATION_SENT`] and [`LOCATION_RECEIVED`] add with its component. An
/// iPhone rejected a list with AccessoryWiFiConfigurationInformation alone.
pub const SENT: [u16; 11] = [
    ACCESSORY_WIFI_CONFIGURATION_INFORMATION,
    START_NOW_PLAYING_UPDATES,
    STOP_NOW_PLAYING_UPDATES,
    SET_NOW_PLAYING_INFORMATION,
    START_POWER_UPDATES,
    STOP_POWER_UPDATES,
    START_COMMUNICATIONS_UPDATES,
    STOP_COMMUNICATIONS_UPDATES,
    START_CALL_STATE_UPDATES,
    STOP_CALL_STATE_UPDATES,
    CARPLAY_START_SESSION,
];
pub const RECEIVED: [u16; 9] = [
    WIRELESS_CARPLAY_UPDATE,
    DEVICE_TRANSPORT_IDENTIFIER_NOTIFICATION,
    REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION,
    NOW_PLAYING_UPDATE,
    POWER_UPDATE,
    COMMUNICATIONS_UPDATE,
    CALL_STATE_UPDATE,
    DEVICE_TIME_UPDATE,
    CARPLAY_AVAILABILITY,
];
/// The location component's messages.
pub const LOCATION_SENT: [u16; 1] = [LOCATION_INFORMATION];
pub const LOCATION_RECEIVED: [u16; 2] = [START_LOCATION_INFORMATION, STOP_LOCATION_INFORMATION];

/// Who the accessory is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub name: String,
    pub model: String,
    pub manufacturer: String,
    pub serial_number: String,
    pub firmware_version: String,
    pub hardware_version: String,
    /// As "en".
    pub language: String,
}

/// IdentificationInformation for an iPhone on the Bluetooth adapter at
/// `bluetooth`, as written: 2C:CF:67:E1:98:4D is `[0x2C, 0xCF, ...]`. With
/// anything on `offer`, the location component and its messages.
pub fn information(identity: &Identity, bluetooth: [u8; 6], offer: Offer) -> Message {
    let ids = |ids: &[&[u16]]| -> Vec<u8> {
        ids.iter()
            .flat_map(|ids| ids.iter())
            .flat_map(|id| id.to_be_bytes())
            .collect()
    };
    let (sent, received): (&[u16], &[u16]) = if offer.any() {
        (&LOCATION_SENT, &LOCATION_RECEIVED)
    } else {
        (&[], &[])
    };
    let mut parameters = vec![
        Parameter::string(NAME, &identity.name),
        Parameter::string(MODEL_IDENTIFIER, &identity.model),
        Parameter::string(MANUFACTURER, &identity.manufacturer),
        Parameter::string(SERIAL_NUMBER, &identity.serial_number),
        Parameter::string(FIRMWARE_VERSION, &identity.firmware_version),
        Parameter::string(HARDWARE_VERSION, &identity.hardware_version),
        Parameter::bytes(MESSAGES_SENT_BY_ACCESSORY, &ids(&[&SENT, sent])),
        Parameter::bytes(MESSAGES_RECEIVED_FROM_DEVICE, &ids(&[&RECEIVED, received])),
        Parameter::u8(POWER_PROVIDING_CAPABILITY, POWER_NONE),
        Parameter::u16(MAXIMUM_CURRENT_DRAWN_FROM_DEVICE, 0),
        Parameter::string(CURRENT_LANGUAGE, &identity.language),
        Parameter::string(SUPPORTED_LANGUAGE, &identity.language),
        Parameter::group(
            BLUETOOTH_TRANSPORT_COMPONENT,
            &[
                Parameter::u16(COMPONENT_IDENTIFIER, BLUETOOTH_COMPONENT),
                Parameter::string(COMPONENT_NAME, "Bluetooth"),
                Parameter::flag(SUPPORTS_IAP2_CONNECTION),
                Parameter::bytes(BLUETOOTH_MEDIA_ACCESS_CONTROL_ADDRESS, &bluetooth),
            ],
        ),
    ];
    if offer.any() {
        let mut location = vec![
            Parameter::u16(COMPONENT_IDENTIFIER, LOCATION_COMPONENT),
            Parameter::string(COMPONENT_NAME, &identity.name),
        ];
        if offer.fixes {
            location.push(Parameter::flag(GLOBAL_POSITIONING_SYSTEM_FIX_DATA));
            location.push(Parameter::flag(
                RECOMMENDED_MINIMUM_SPECIFIC_GPS_TRANSIT_DATA,
            ));
        }
        if offer.speed {
            location.push(Parameter::flag(VEHICLE_SPEED_DATA));
        }
        parameters.push(Parameter::group(LOCATION_INFORMATION_COMPONENT, &location));
    }
    parameters.push(Parameter::group(
        WIRELESS_CARPLAY_TRANSPORT_COMPONENT,
        &[
            Parameter::u16(COMPONENT_IDENTIFIER, WIRELESS_CARPLAY_COMPONENT),
            Parameter::string(COMPONENT_NAME, "Wireless CarPlay"),
            Parameter::flag(SUPPORTS_IAP2_CONNECTION),
            Parameter::flag(SUPPORTS_CARPLAY),
        ],
    ));
    Message::new(IDENTIFICATION_INFORMATION, parameters)
}

/// Whether an IdentificationRejected message refuses the location: its
/// component, or one of its messages in the lists.
pub fn refuses_location(message: &Message) -> bool {
    let location: Vec<u16> = LOCATION_SENT
        .iter()
        .chain(LOCATION_RECEIVED.iter())
        .copied()
        .collect();
    message.parameters.iter().any(|parameter| {
        parameter.id == LOCATION_INFORMATION_COMPONENT
            || ([MESSAGES_SENT_BY_ACCESSORY, MESSAGES_RECEIVED_FROM_DEVICE].contains(&parameter.id)
                && parameter
                    .data
                    .chunks(2)
                    .filter(|id| id.len() == 2)
                    .any(|id| location.contains(&u16::from_be_bytes([id[0], id[1]]))))
    })
}

/// The parameters an IdentificationRejected message names, as the log shows
/// them, with what they hold: for the message lists, the messages refused.
pub fn rejected(message: &Message) -> Vec<String> {
    message
        .parameters
        .iter()
        .map(|parameter| {
            let name = match parameter_name(parameter.id) {
                Some(name) => name.to_string(),
                None => format!("parameter {}", parameter.id),
            };
            let data = &parameter.data;
            let lists = [MESSAGES_SENT_BY_ACCESSORY, MESSAGES_RECEIVED_FROM_DEVICE];
            if data.is_empty() {
                name
            } else if lists.contains(&parameter.id) && data.len() % 2 == 0 {
                let ids: Vec<String> = data
                    .chunks(2)
                    .map(|id| format!("0x{:04X}", u16::from_be_bytes([id[0], id[1]])))
                    .collect();
                format!("{name} ({})", ids.join(" "))
            } else {
                let bytes: String = data.iter().map(|b| format!("{b:02x}")).collect();
                format!("{name} ({bytes})")
            }
        })
        .collect()
}

fn parameter_name(id: u16) -> Option<&'static str> {
    Some(match id {
        NAME => "name",
        MODEL_IDENTIFIER => "model identifier",
        MANUFACTURER => "manufacturer",
        SERIAL_NUMBER => "serial number",
        FIRMWARE_VERSION => "firmware version",
        HARDWARE_VERSION => "hardware version",
        MESSAGES_SENT_BY_ACCESSORY => "messages sent by the accessory",
        MESSAGES_RECEIVED_FROM_DEVICE => "messages received from the iPhone",
        POWER_PROVIDING_CAPABILITY => "power providing capability",
        MAXIMUM_CURRENT_DRAWN_FROM_DEVICE => "maximum current drawn",
        CURRENT_LANGUAGE => "current language",
        SUPPORTED_LANGUAGE => "supported language",
        BLUETOOTH_TRANSPORT_COMPONENT => "Bluetooth transport component",
        LOCATION_INFORMATION_COMPONENT => "location information component",
        WIRELESS_CARPLAY_TRANSPORT_COMPONENT => "wireless CarPlay transport component",
        _ => return None,
    })
}
