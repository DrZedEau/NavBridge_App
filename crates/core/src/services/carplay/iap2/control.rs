//! The control session's messages: `40 40`, the message's length and id, then
//! its parameters, each its length, id and data. Lengths are big-endian and
//! count their own header (6 bytes for a message, 4 for a parameter).
//! Parameters can hold parameters (groups); strings end with a NUL byte.

const START: [u8; 2] = [0x40, 0x40];
const MESSAGE_HEADER: usize = 6;
const PARAMETER_HEADER: usize = 4;

pub const REQUEST_AUTHENTICATION_CERTIFICATE: u16 = 0xAA00;
pub const AUTHENTICATION_CERTIFICATE: u16 = 0xAA01;
pub const REQUEST_AUTHENTICATION_CHALLENGE_RESPONSE: u16 = 0xAA02;
pub const AUTHENTICATION_RESPONSE: u16 = 0xAA03;
pub const AUTHENTICATION_FAILED: u16 = 0xAA04;
pub const AUTHENTICATION_SUCCEEDED: u16 = 0xAA05;

pub const START_IDENTIFICATION: u16 = 0x1D00;
pub const IDENTIFICATION_INFORMATION: u16 = 0x1D01;
pub const IDENTIFICATION_ACCEPTED: u16 = 0x1D02;
pub const IDENTIFICATION_REJECTED: u16 = 0x1D03;

/// Wireless CarPlay: whether the iPhone can start it, and starting it.
pub const CARPLAY_AVAILABILITY: u16 = 0x4300;
pub const CARPLAY_START_SESSION: u16 = 0x4301;

pub const DEVICE_TIME_UPDATE: u16 = 0x4E0B;
pub const WIRELESS_CARPLAY_UPDATE: u16 = 0x4E0D;
pub const DEVICE_TRANSPORT_IDENTIFIER_NOTIFICATION: u16 = 0x4E0E;

/// Calls and communications, which the accessory may follow.
pub const START_CALL_STATE_UPDATES: u16 = 0x4154;
pub const CALL_STATE_UPDATE: u16 = 0x4155;
pub const STOP_CALL_STATE_UPDATES: u16 = 0x4156;
pub const START_COMMUNICATIONS_UPDATES: u16 = 0x4157;
pub const COMMUNICATIONS_UPDATE: u16 = 0x4158;
pub const STOP_COMMUNICATIONS_UPDATES: u16 = 0x4159;

/// What the iPhone plays.
pub const START_NOW_PLAYING_UPDATES: u16 = 0x5000;
pub const NOW_PLAYING_UPDATE: u16 = 0x5001;
pub const STOP_NOW_PLAYING_UPDATES: u16 = 0x5002;
pub const SET_NOW_PLAYING_INFORMATION: u16 = 0x5003;

/// The iPhone's power.
pub const START_POWER_UPDATES: u16 = 0xAE00;
pub const POWER_UPDATE: u16 = 0xAE01;
pub const STOP_POWER_UPDATES: u16 = 0xAE02;

/// The iPhone asks for the network the accessory offers, to join it.
pub const REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION: u16 = 0x5702;
pub const ACCESSORY_WIFI_CONFIGURATION_INFORMATION: u16 = 0x5703;

/// The car's position: the iPhone asks for NMEA sentences of some types, gets
/// them one by one, and stops them.
pub const START_LOCATION_INFORMATION: u16 = 0xFFFA;
pub const LOCATION_INFORMATION: u16 = 0xFFFB;
pub const STOP_LOCATION_INFORMATION: u16 = 0xFFFC;

/// A message's name, as the log shows it.
pub fn name(id: u16) -> Option<&'static str> {
    Some(match id {
        REQUEST_AUTHENTICATION_CERTIFICATE => "RequestAuthenticationCertificate",
        AUTHENTICATION_CERTIFICATE => "AuthenticationCertificate",
        REQUEST_AUTHENTICATION_CHALLENGE_RESPONSE => "RequestAuthenticationChallengeResponse",
        AUTHENTICATION_RESPONSE => "AuthenticationResponse",
        AUTHENTICATION_FAILED => "AuthenticationFailed",
        AUTHENTICATION_SUCCEEDED => "AuthenticationSucceeded",
        START_IDENTIFICATION => "StartIdentification",
        IDENTIFICATION_INFORMATION => "IdentificationInformation",
        IDENTIFICATION_ACCEPTED => "IdentificationAccepted",
        IDENTIFICATION_REJECTED => "IdentificationRejected",
        CARPLAY_AVAILABILITY => "CarPlayAvailability",
        CARPLAY_START_SESSION => "CarPlayStartSession",
        DEVICE_TIME_UPDATE => "DeviceTimeUpdate",
        WIRELESS_CARPLAY_UPDATE => "WirelessCarPlayUpdate",
        START_CALL_STATE_UPDATES => "StartCallStateUpdates",
        CALL_STATE_UPDATE => "CallStateUpdate",
        STOP_CALL_STATE_UPDATES => "StopCallStateUpdates",
        START_COMMUNICATIONS_UPDATES => "StartCommunicationsUpdates",
        COMMUNICATIONS_UPDATE => "CommunicationsUpdate",
        STOP_COMMUNICATIONS_UPDATES => "StopCommunicationsUpdates",
        START_NOW_PLAYING_UPDATES => "StartNowPlayingUpdates",
        NOW_PLAYING_UPDATE => "NowPlayingUpdate",
        STOP_NOW_PLAYING_UPDATES => "StopNowPlayingUpdates",
        SET_NOW_PLAYING_INFORMATION => "SetNowPlayingInformation",
        START_POWER_UPDATES => "StartPowerUpdates",
        POWER_UPDATE => "PowerUpdate",
        STOP_POWER_UPDATES => "StopPowerUpdates",
        DEVICE_TRANSPORT_IDENTIFIER_NOTIFICATION => "DeviceTransportIdentifierNotification",
        REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION => {
            "RequestAccessoryWiFiConfigurationInformation"
        }
        ACCESSORY_WIFI_CONFIGURATION_INFORMATION => "AccessoryWiFiConfigurationInformation",
        START_LOCATION_INFORMATION => "StartLocationInformation",
        LOCATION_INFORMATION => "LocationInformation",
        STOP_LOCATION_INFORMATION => "StopLocationInformation",
        _ => return None,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parameter {
    pub id: u16,
    pub data: Vec<u8>,
}

impl Parameter {
    pub fn bytes(id: u16, data: &[u8]) -> Self {
        Self {
            id,
            data: data.to_vec(),
        }
    }

    /// A parameter whose presence is its meaning.
    pub fn flag(id: u16) -> Self {
        Self::bytes(id, &[])
    }

    pub fn string(id: u16, text: &str) -> Self {
        let mut data = text.as_bytes().to_vec();
        data.push(0);
        Self { id, data }
    }

    pub fn u8(id: u16, value: u8) -> Self {
        Self::bytes(id, &[value])
    }

    pub fn u16(id: u16, value: u16) -> Self {
        Self::bytes(id, &value.to_be_bytes())
    }

    pub fn u32(id: u16, value: u32) -> Self {
        Self::bytes(id, &value.to_be_bytes())
    }

    pub fn group(id: u16, parameters: &[Parameter]) -> Self {
        Self {
            id,
            data: encode_parameters(parameters),
        }
    }

    /// The text of a string parameter, without its NUL.
    pub fn text(&self) -> Option<&str> {
        let text = self.data.strip_suffix(&[0]).unwrap_or(&self.data);
        std::str::from_utf8(text).ok()
    }

    /// The parameters a group holds.
    pub fn members(&self) -> Result<Vec<Parameter>, String> {
        decode_parameters(&self.data)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub id: u16,
    pub parameters: Vec<Parameter>,
}

impl Message {
    pub fn new(id: u16, parameters: Vec<Parameter>) -> Self {
        Self { id, parameters }
    }

    pub fn parameter(&self, id: u16) -> Option<&Parameter> {
        self.parameters.iter().find(|p| p.id == id)
    }

    pub fn encode(&self) -> Vec<u8> {
        let parameters = encode_parameters(&self.parameters);
        let mut message = Vec::with_capacity(MESSAGE_HEADER + parameters.len());
        message.extend_from_slice(&START);
        message.extend_from_slice(&((MESSAGE_HEADER + parameters.len()) as u16).to_be_bytes());
        message.extend_from_slice(&self.id.to_be_bytes());
        message.extend_from_slice(&parameters);
        message
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < MESSAGE_HEADER || bytes[..2] != START {
            return Err("not a control session message".into());
        }
        let length = u16::from_be_bytes([bytes[2], bytes[3]]) as usize;
        if length < MESSAGE_HEADER || length > bytes.len() {
            return Err(format!(
                "control message of {length} bytes in {} received",
                bytes.len()
            ));
        }
        Ok(Self {
            id: u16::from_be_bytes([bytes[4], bytes[5]]),
            parameters: decode_parameters(&bytes[MESSAGE_HEADER..length])?,
        })
    }
}

fn encode_parameters(parameters: &[Parameter]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for parameter in parameters {
        let length = (PARAMETER_HEADER + parameter.data.len()) as u16;
        bytes.extend_from_slice(&length.to_be_bytes());
        bytes.extend_from_slice(&parameter.id.to_be_bytes());
        bytes.extend_from_slice(&parameter.data);
    }
    bytes
}

fn decode_parameters(mut bytes: &[u8]) -> Result<Vec<Parameter>, String> {
    let mut parameters = Vec::new();
    while !bytes.is_empty() {
        if bytes.len() < PARAMETER_HEADER {
            return Err("truncated control message parameter".into());
        }
        let length = u16::from_be_bytes([bytes[0], bytes[1]]) as usize;
        if length < PARAMETER_HEADER || length > bytes.len() {
            return Err(format!(
                "control message parameter of {length} bytes in {} left",
                bytes.len()
            ));
        }
        parameters.push(Parameter {
            id: u16::from_be_bytes([bytes[2], bytes[3]]),
            data: bytes[PARAMETER_HEADER..length].to_vec(),
        });
        bytes = &bytes[length..];
    }
    Ok(parameters)
}

/// Control messages from a session's data: a message can span packets, and a
/// packet hold several.
#[derive(Default)]
pub struct Reassembler {
    pending: Vec<u8>,
}

impl Reassembler {
    pub fn push(&mut self, data: &[u8]) -> Vec<Result<Message, String>> {
        self.pending.extend_from_slice(data);
        let mut messages = Vec::new();
        while self.pending.len() >= PARAMETER_HEADER {
            let length = u16::from_be_bytes([self.pending[2], self.pending[3]]) as usize;
            if self.pending[..2] != START || length < MESSAGE_HEADER {
                messages.push(Err(format!(
                    "{} bytes that start no control message",
                    self.pending.len()
                )));
                self.pending.clear();
                break;
            }
            if self.pending.len() < length {
                break;
            }
            let message: Vec<u8> = self.pending.drain(..length).collect();
            messages.push(Message::decode(&message));
        }
        messages
    }
}

/// `message` as the log shows it: its name, then each parameter as text, a
/// number, or its first bytes.
pub fn describe(message: &Message) -> String {
    let mut text = match name(message.id) {
        Some(name) => format!("{name} (0x{:04X})", message.id),
        None => format!("0x{:04X}", message.id),
    };
    for parameter in &message.parameters {
        text.push_str(&format!(" {}={}", parameter.id, value(&parameter.data)));
    }
    text
}

fn value(data: &[u8]) -> String {
    let printable = |text: &[u8]| !text.is_empty() && text.iter().all(|b| (0x20..0x7F).contains(b));
    match data {
        [] => "flag".into(),
        [text @ .., 0] if printable(text) => format!("{:?}", String::from_utf8_lossy(text)),
        [byte] => byte.to_string(),
        [a, b] => u16::from_be_bytes([*a, *b]).to_string(),
        _ => {
            let shown: String = data.iter().take(24).map(|b| format!("{b:02x}")).collect();
            if data.len() > 24 {
                format!("{shown}... ({} bytes)", data.len())
            } else {
                shown
            }
        }
    }
}
