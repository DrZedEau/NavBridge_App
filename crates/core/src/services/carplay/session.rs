//! The CarPlay session on the receiver's control channel, once pair-verify
//! has encrypted it: the iPhone's requests and the car's answers, without
//! I/O. In the order an iPhone makes them:
//!
//! - auth-setup: the iPhone's X25519 key. The car answers with its own, the
//!   MFi coprocessor's certificate, and the coprocessor's signature of both
//!   keys, encrypted with their shared secret: the car is MFi-made.
//! - GET /info: who the car is: its screen, its input devices (HID), and
//!   the audio it takes.
//! - SETUP, first without streams: the session's event channel and timing,
//!   each on a port of the car's. Then with streams: the screen (110, 111)
//!   and audio (100 to 102), each on ports of the car's and sealed with a
//!   key of the stream's own.
//! - TEARDOWN ends streams. POST /command carries the iPhone's commands
//!   ([`Command`]): requestUI asks for the car's own screen, as its button
//!   with the car maker's logo does, and the car keeps CarPlay's screen and
//!   switches to the navigation's picture; duckAudio turns the iPhone's media
//!   down while it speaks (Siri, directions), and unduckAudio brings it back.
//!   RECORD and the rest are acknowledged, as LIVI acknowledges what it does
//!   not handle.
//!
//! What reaches past the session, the coprocessor and the sockets, goes
//! through [`Outside`]: the receiver's `streams::Streams`, or a stand-in in
//! the tests.

use std::fmt;
use std::io;
use std::time::Duration;

use navbridge_common::{VideoCodec, MEDIA_DPI, MEDIA_HEIGHT, MEDIA_WIDTH};
use tracing::info;

use super::bplist::{self, dict, Value};
use super::crypto::{self, Ephemeral};
use super::mfi::{Coprocessor, Registers};
use super::receiver::{Announcement, Request, FEATURE_BITS, SOURCE_VERSION};

pub const PLIST_TYPE: &str = "application/x-apple-binary-plist";
pub const OCTET_TYPE: &str = "application/octet-stream";

pub const OK: &str = "200 OK";
pub const BAD_REQUEST: &str = "400 Bad Request";
pub const FAILED: &str = "500 Internal Server Error";

// Stream types, as SETUP names them.
pub const MAIN_AUDIO: i128 = 100;
pub const ALT_AUDIO: i128 = 101;
pub const MAIN_HIGH_AUDIO: i128 = 102;
pub const MAIN_SCREEN: i128 = 110;
pub const ALT_SCREEN: i128 = 111;

/// auth-setup's first byte, before the iPhone's key.
pub const AUTH_VERSION: u8 = 0x01;
/// auth-setup's X-Apple-AT for MFi4's mutual authentication.
const MUTUAL_AUTHENTICATION: &str = "32";

/// The screen CarPlay draws: Android Auto's size, whatever the UI size.
pub const SCREEN_PIXELS: (u16, u16) = (800, 480);
/// The points iOS 26 best fits on the car's screen: 2.655 a millimetre, as
/// others found in its CarKit (CROptimalPointsPerMM). It draws a screen of
/// these pixels at 2 a point.
const POINTS_PER_METRE: u32 = 2655;
const PIXELS_PER_POINT: u32 = 2;
/// The widths the screen can be said to have, in millimetres: iPhones showed
/// nothing on some wider than 400, as OpenAutoLink found.
const WIDTH_MILLIMETRES: std::ops::RangeInclusive<u32> = 100..=400;
/// As Android Auto is asked for.
const SCREEN_FPS: i32 = 60;
/// The screen's identifier, which the input devices name.
pub const SCREEN_UUID: &str = "4e617642-7269-4467-a500-000000000110";
/// Knobs, and touch, as LIVI's screens have them.
const SCREEN_FEATURES: i32 = 0x08 | 0x02;
/// As LIVI gives it.
const PRIMARY_INPUT: i32 = 3;

/// The input devices' identifiers; hidSendReport names them in hex.
pub const TOUCH_UID: u32 = 0x4e42_0001;
pub const KNOB_UID: u32 = 0x4e42_0002;
pub const MEDIA_UID: u32 = 0x4e42_0003;
pub const TELEPHONY_UID: u32 = 0x4e42_0004;
/// Fingers the touch screen reports at once.
pub const TOUCH_CONTACTS: usize = 2;

/// A knob, as LIVI's: select (button 1), home and back (AC Home, AC Back: an
/// iPhone takes any other button for select), five bits of padding, then a
/// pointer's X and Y, a nudge each (-127 to 127), and the wheel's steps, each
/// a signed byte: a report of four bytes. With X and Y from -1 to 1 and no
/// pointer, an iPhone moved the focus for a turn only at the next report.
#[rustfmt::skip]
pub const KNOB_DESCRIPTOR: [u8; 70] = [
    0x05, 0x01, // Usage Page (Generic Desktop)
    0x09, 0x08, // Usage (Multi-axis Controller)
    0xA1, 0x01, // Collection (Application)
    0x05, 0x09, //   Usage Page (Button)
    0x09, 0x01, //   Usage (Button 1)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x01, //   Logical Maximum (1)
    0x75, 0x01, //   Report Size (1)
    0x95, 0x01, //   Report Count (1)
    0x81, 0x02, //   Input (Data, Variable, Absolute)
    0x05, 0x0C, //   Usage Page (Consumer)
    0x0A, 0x23, 0x02, //   Usage (AC Home)
    0x0A, 0x24, 0x02, //   Usage (AC Back)
    0x95, 0x02, //   Report Count (2)
    0x81, 0x02, //   Input (Data, Variable, Absolute)
    0x95, 0x05, //   Report Count (5)
    0x81, 0x01, //   Input (Constant)
    0x05, 0x01, //   Usage Page (Generic Desktop)
    0x09, 0x01, //   Usage (Pointer)
    0xA1, 0x00, //   Collection (Physical)
    0x09, 0x30, //     Usage (X)
    0x09, 0x31, //     Usage (Y)
    0x15, 0x81, //     Logical Minimum (-127)
    0x25, 0x7F, //     Logical Maximum (127)
    0x75, 0x08, //     Report Size (8)
    0x95, 0x02, //     Report Count (2)
    0x81, 0x02, //     Input (Data, Variable, Absolute)
    0xC0, //   End Collection
    0x09, 0x38, //   Usage (Wheel)
    0x15, 0x81, //   Logical Minimum (-127)
    0x25, 0x7F, //   Logical Maximum (127)
    0x75, 0x08, //   Report Size (8)
    0x95, 0x01, //   Report Count (1)
    0x81, 0x06, //   Input (Data, Variable, Relative)
    0xC0, // End Collection
];

/// The media keys, from the Consumer page: a report of one byte, the key's
/// place in the list (1 play/pause, 2 next, 3 previous), 0 none.
#[rustfmt::skip]
pub const MEDIA_DESCRIPTOR: [u8; 25] = [
    0x05, 0x0C, // Usage Page (Consumer)
    0x09, 0x01, // Usage (Consumer Control)
    0xA1, 0x01, // Collection (Application)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x03, //   Logical Maximum (3)
    0x09, 0x00, //   Usage (none)
    0x09, 0xCD, //   Usage (Play/Pause)
    0x09, 0xB5, //   Usage (Scan Next Track)
    0x09, 0xB6, //   Usage (Scan Previous Track)
    0x75, 0x08, //   Report Size (8)
    0x95, 0x01, //   Report Count (1)
    0x81, 0x00, //   Input (Data, Array, Absolute)
    0xC0, // End Collection
];

/// Call keys: none, then by their place in the list (1 hook switch, 2
/// flash, 3 drop, 4 mute), as LIVI's car lists them.
#[rustfmt::skip]
pub const TELEPHONY_DESCRIPTOR: [u8; 27] = [
    0x05, 0x0B, // Usage Page (Telephony)
    0x09, 0x07, // Usage (Programmable Button), as LIVI's
    0xA1, 0x01, // Collection (Application)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x04, //   Logical Maximum (4)
    0x09, 0x00, //   Usage (none)
    0x09, 0x20, //   Usage (Hook Switch)
    0x09, 0x21, //   Usage (Flash)
    0x09, 0x26, //   Usage (Drop)
    0x09, 0x2F, //   Usage (Phone Mute)
    0x75, 0x08, //   Report Size (8)
    0x95, 0x01, //   Report Count (1)
    0x81, 0x00, //   Input (Data, Array, Absolute)
    0xC0, // End Collection
];

/// The car's tile among CarPlay's apps, which gives the car its own screen:
/// a car at 120, 180 and 256 pixels, as LIVI gives its icon. Without one,
/// the iPhone draws a blank tile that the knob passes by.
pub const CAR_ICONS: [(u32, &[u8]); 3] = [
    (120, include_bytes!("car-icon-120.png")),
    (180, include_bytes!("car-icon-180.png")),
    (256, include_bytes!("car-icon-256.png")),
];
pub const CAR_ICON_LABEL: &str = "Car";

// Audio formats, a bit each, as /info's audioFormats and SETUP's audioFormat
// name them (LIVI's table). 16-bit PCM at 8, 16, 24 and 32 kHz, mono and
// stereo; the same, mono only; then 48 kHz.
const PCM_VOICE: i32 = 0x3FC;
const PCM_VOICE_MONO: i32 = 0x154;
const PCM_48K_MONO: i32 = 0x4000;
const PCM_48K_STEREO: i32 = 0x8000;
/// AAC-LC, 48 kHz stereo.
const AAC_LC_48K_STEREO: i32 = 0x80_0000;
/// Opus, mono, at 16, 24 and 48 kHz.
const OPUS: i32 = 0x7000_0000;

/// An audio stream, as SETUP asks for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioStream {
    /// 100, 101 or 102.
    pub kind: i128,
    /// What it plays: media, telephony, speechRecognition, alert, default.
    pub audio_type: String,
    /// One of audioFormats' bits.
    pub format: i128,
    /// For an input stream (Siri's, a call's): where the car's microphone
    /// goes.
    pub microphone: Option<Microphone>,
}

/// Where the car's microphone goes, for an input stream: the iPhone's data
/// port, and the stream's input key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Microphone {
    pub port: u16,
    pub key: [u8; 32],
}

/// The keys a stream is sealed with: the iPhone's sound, and the car's.
const OUTPUT_KEY: &str = "DataStream-Output-Encryption-Key";
const INPUT_KEY: &str = "DataStream-Input-Encryption-Key";

/// What an answer carries.
#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    Empty,
    Octets(Vec<u8>),
    Plist(Value),
}

impl Body {
    pub fn content_type(&self) -> Option<&'static str> {
        match self {
            Body::Empty => None,
            Body::Octets(_) => Some(OCTET_TYPE),
            Body::Plist(_) => Some(PLIST_TYPE),
        }
    }

    pub fn bytes(&self) -> Vec<u8> {
        match self {
            Body::Empty => Vec::new(),
            Body::Octets(bytes) => bytes.clone(),
            Body::Plist(value) => bplist::encode(value),
        }
    }
}

/// As the log shows it.
impl fmt::Display for Body {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Body::Empty => write!(f, "nothing"),
            Body::Octets(bytes) => write!(f, "{} bytes", bytes.len()),
            Body::Plist(value) => write!(f, "{value}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    pub status: &'static str,
    pub body: Body,
    /// Why the request was refused, for the log.
    pub error: Option<String>,
}

impl Reply {
    fn ok(body: Body) -> Self {
        Self {
            status: OK,
            body,
            error: None,
        }
    }

    fn refused(status: &'static str, error: String) -> Self {
        Self {
            status,
            body: Body::Empty,
            error: Some(error),
        }
    }
}

/// What the session reaches past itself.
pub trait Outside {
    type Registers: Registers;

    /// The MFi coprocessor, for auth-setup.
    fn coprocessor(&mut self) -> io::Result<Coprocessor<Self::Registers>>;

    /// Waits for the iPhone's event channel; its port. `keys` are
    /// Events-Read-Encryption-Key's, which the iPhone seals with, then
    /// Events-Write-Encryption-Key's, which the car seals with, as LIVI has
    /// them.
    fn events(&mut self, keys: [[u8; 32]; 2]) -> Result<u16, String>;

    /// Answers the iPhone's timing requests and, given the iPhone's timing
    /// port, asks its own; the car's port.
    fn timing(&mut self, iphone: Option<u16>) -> Result<u16, String>;

    /// Waits for the screen stream of type `kind`, sealed with `key`; its
    /// port.
    fn screen(&mut self, kind: i128, key: [u8; 32]) -> Result<u16, String>;

    /// Takes the audio stream `stream`, sealed with `key`; its data and
    /// control ports.
    fn audio(&mut self, stream: &AudioStream, key: [u8; 32]) -> Result<(u16, u16), String>;

    /// Ends the streams of these types; with None, all the session's.
    fn teardown(&mut self, kinds: Option<Vec<i128>>);

    /// Carries out the iPhone's `command`.
    fn command(&mut self, command: Command);
}

/// What the iPhone asks of the car with POST /command, on the control or the
/// event channel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    /// requestUI: the car's own screen.
    CarScreen,
    /// duckAudio or unduckAudio: the level its media plays at.
    Duck(Duck),
}

/// The level the iPhone's media is to play at, `db` from its full level,
/// reached over `ramp`: duckAudio's volume while the iPhone speaks, in dB as
/// LIVI reads it, then unduckAudio's full level.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Duck {
    pub db: f32,
    pub ramp: Duration,
}

/// duckAudio's level when it gives none: about Android Auto's ducking, a
/// quarter.
pub const DUCK_DB: f32 = -12.0;
/// The longest fade the car takes from the iPhone.
const LONGEST_RAMP_MS: f64 = 10_000.0;

impl Duck {
    /// What the media's samples are multiplied by: never louder than they
    /// come.
    pub fn level(&self) -> f32 {
        10f32.powf(self.db / 20.0).clamp(0.0, 1.0)
    }
}

/// The command `request` carries, if it is POST /command with one the car
/// takes.
pub fn command(request: &Request) -> Option<Command> {
    if request.method != "POST" || !request.path.ends_with("/command") {
        return None;
    }
    let body = bplist::decode(&request.body).ok()?;
    let number = |key: &str| {
        body.get("params")
            .and_then(|params| params.get(key))
            .and_then(Value::number)
            .filter(|number| number.is_finite())
    };
    let ramp = number("durationMs").map_or(Duration::ZERO, |ms| {
        Duration::from_millis(ms.clamp(0.0, LONGEST_RAMP_MS) as u64)
    });
    match body.get("type").and_then(Value::text)? {
        "requestUI" => Some(Command::CarScreen),
        "duckAudio" => Some(Command::Duck(Duck {
            db: number("volume").map_or(DUCK_DB, |db| db as f32),
            ramp,
        })),
        "unduckAudio" => Some(Command::Duck(Duck { db: 0.0, ramp })),
        _ => None,
    }
}

/// The display as it stays throughout a CarPlay session.
#[derive(Clone, Copy)]
pub struct Display {
    /// The columns the iPhone leaves black, half on each side.
    pub margin: u32,
    /// The UI size, as Android Auto's DPI on the same pixels.
    pub dpi: u32,
}

impl Display {
    /// The size to give the iPhone, which takes no DPI: on a larger screen it
    /// draws its interface smaller. At MEDIA_DPI it is the one iOS best fits
    /// with 2 pixels a point, and the others follow, so that CarPlay changes as
    /// Android Auto does. It is the whole screen's, whatever the margin, and
    /// in its shape: iOS stretches the picture of any other.
    pub fn millimetres(self) -> (u32, u32) {
        let dpi = if self.dpi == 0 { MEDIA_DPI } else { self.dpi };
        let millipoints = MEDIA_WIDTH * MEDIA_DPI * 1000 / (PIXELS_PER_POINT * dpi);
        let width = ((millipoints + POINTS_PER_METRE / 2) / POINTS_PER_METRE)
            .clamp(*WIDTH_MILLIMETRES.start(), *WIDTH_MILLIMETRES.end());
        let height = (width * MEDIA_HEIGHT + MEDIA_WIDTH / 2) / MEDIA_WIDTH;
        (width, height)
    }
}

pub struct Session<O> {
    outside: O,
    car: Announcement,
    display: Display,
    /// What GET /info offers. SETUP can narrow this to H.264.
    codec: VideoCodec,
    /// pair-verify's secret, which the session's other keys come from.
    shared: Vec<u8>,
}

impl<O: Outside> Session<O> {
    pub fn new(
        outside: O,
        car: Announcement,
        display: Display,
        codec: VideoCodec,
        shared: Vec<u8>,
    ) -> Self {
        Self {
            outside,
            car,
            display,
            codec,
            shared,
        }
    }

    /// The answer to `request`.
    pub fn handle(&mut self, request: &Request) -> Reply {
        let path = request.path.as_str();
        match request.method.as_str() {
            "SETUP" => self.setup(&request.body),
            "TEARDOWN" => self.teardown(&request.body),
            _ if path.ends_with("/auth-setup") => self.auth_setup(request),
            _ if path.ends_with("/info") => {
                Reply::ok(Body::Plist(info(&self.car, self.display, self.codec)))
            }
            _ => {
                if let Some(command) = command(request) {
                    self.outside.command(command);
                }
                Reply::ok(Body::Empty)
            }
        }
    }

    fn auth_setup(&mut self, request: &Request) -> Reply {
        // The mutual authentication (MFi4), which CarPlayStartSession does
        // not offer.
        if request.header("X-Apple-AT") == Some(MUTUAL_AUTHENTICATION) {
            let what = "MFi4's mutual authentication (X-Apple-AT: 32), which the car does not take";
            return Reply::refused(BAD_REQUEST, what.into());
        }
        let body = request.body.as_slice();
        let iphone = match body {
            [AUTH_VERSION, iphone @ ..] if iphone.len() == 32 => iphone,
            _ => {
                let what = format!("auth-setup's body of {} bytes", body.len());
                return Reply::refused(BAD_REQUEST, what);
            }
        };
        let answer = self
            .outside
            .coprocessor()
            .map_err(|e| format!("MFi coprocessor: {e}"))
            .and_then(|mut coprocessor| auth_setup(iphone, &mut coprocessor));
        match answer {
            Ok(answer) => Reply::ok(Body::Octets(answer)),
            Err(e) => Reply::refused(FAILED, e),
        }
    }

    fn setup(&mut self, body: &[u8]) -> Reply {
        let request = match bplist::decode(body) {
            Ok(request) => request,
            Err(e) => return Reply::refused(BAD_REQUEST, format!("SETUP's body: {e}")),
        };
        let answer = match request.get("streams").and_then(Value::array) {
            Some(streams) => self.streams(streams),
            None => self.start(&request),
        };
        match answer {
            Ok(answer) => Reply::ok(Body::Plist(answer)),
            Err(e) => Reply::refused(FAILED, e),
        }
    }

    /// SETUP without streams: the event channel and timing.
    fn start(&mut self, request: &Value) -> Result<Value, String> {
        let keys = [
            crypto::hkdf_sha512(&self.shared, "Events-Salt", "Events-Read-Encryption-Key")?,
            crypto::hkdf_sha512(&self.shared, "Events-Salt", "Events-Write-Encryption-Key")?,
        ];
        let events = self.outside.events(keys)?;
        let iphone = request
            .get("timingPort")
            .and_then(Value::integer)
            .and_then(|port| u16::try_from(port).ok())
            .filter(|port| *port != 0);
        let timing = self.outside.timing(iphone)?;
        let mut answer = vec![("eventPort", events.into()), ("timingPort", timing.into())];
        // HEVC is optional. Only enable it if both sides offered it. Keep
        // the legacy response for older phones and H.264-only sessions.
        if self.codec == VideoCodec::H265 {
            let features = request
                .get("features")
                .and_then(Value::array)
                .unwrap_or_default();
            let offered = |name| features.iter().any(|f| f.text() == Some(name));
            if offered("hevc") {
                let mut enabled = vec!["hevc".into()];
                // Preserve the advertised 4:3 view when acknowledging features.
                if self.display.margin > 0 && offered("viewAreas") {
                    enabled.push("viewAreas".into());
                }
                answer.push(("enabledFeatures", enabled.into()));
                info!("CarPlay: HEVC enabled, the iPhone can still send H.264");
            } else {
                // The iPhone may read /info again after SETUP.
                self.codec = VideoCodec::H264;
                info!("CarPlay: the iPhone did not offer HEVC, using H.264");
            }
        }
        Ok(dict(answer))
    }

    /// SETUP with streams: each the car takes, with its ports.
    fn streams(&mut self, streams: &[Value]) -> Result<Value, String> {
        let mut answers = Vec::new();
        for stream in streams {
            let kind = stream.get("type").and_then(Value::integer);
            let id = stream.get("streamConnectionID");
            let answer = match (kind, id) {
                (Some(kind @ (MAIN_SCREEN | ALT_SCREEN)), Some(id)) => {
                    let port = self
                        .outside
                        .screen(kind, self.stream_key(id, OUTPUT_KEY)?)?;
                    dict([("type", kind.into()), ("dataPort", port.into())])
                }
                (Some(kind @ (MAIN_AUDIO | ALT_AUDIO | MAIN_HIGH_AUDIO)), Some(id)) => {
                    // The main audio stream with a port of the iPhone's
                    // takes the car's microphone, as LIVI reads it.
                    let microphone = match stream.get("dataPort").and_then(Value::integer) {
                        Some(port) if kind == MAIN_AUDIO => Some(Microphone {
                            port: u16::try_from(port)
                                .map_err(|_| format!("a dataPort of {port}"))?,
                            key: self.stream_key(id, INPUT_KEY)?,
                        }),
                        _ => None,
                    };
                    let audio = AudioStream {
                        kind,
                        audio_type: stream
                            .get("audioType")
                            .and_then(Value::text)
                            .unwrap_or("media")
                            .into(),
                        format: stream
                            .get("audioFormat")
                            .and_then(Value::integer)
                            .unwrap_or(0),
                        microphone,
                    };
                    let key = self.stream_key(id, OUTPUT_KEY)?;
                    let (data, control) = self.outside.audio(&audio, key)?;
                    dict([
                        ("type", kind.into()),
                        ("dataPort", data.into()),
                        ("controlPort", control.into()),
                        ("streamConnectionID", id.clone()),
                    ])
                }
                _ => {
                    info!(%stream, "CarPlay: a stream the car does not take");
                    continue;
                }
            };
            answers.push(answer);
        }
        Ok(dict([("streams", answers.into())]))
    }

    /// A key a stream is sealed with, `info` saying which: from pair-verify's
    /// secret and the stream's connection identifier, in decimal.
    fn stream_key(&self, id: &Value, info: &str) -> Result<[u8; 32], String> {
        let id = connection_id(id).ok_or_else(|| format!("a streamConnectionID of {id}"))?;
        crypto::hkdf_sha512(&self.shared, &format!("DataStream-Salt{id}"), info)
    }

    /// The streams it names, or all.
    fn teardown(&mut self, body: &[u8]) -> Reply {
        let kinds = bplist::decode(body).ok().and_then(|request| {
            let streams = request.get("streams")?.array()?;
            Some(
                streams
                    .iter()
                    .filter_map(|stream| stream.get("type").and_then(Value::integer))
                    .collect(),
            )
        });
        self.outside.teardown(kinds);
        Reply::ok(Body::Empty)
    }
}

/// A stream's connection identifier: 64 bits, written signed or not.
pub fn connection_id(id: &Value) -> Option<u64> {
    let id = id.integer()?;
    match i64::try_from(id) {
        Ok(signed) if signed < 0 => Some(signed as u64),
        _ => u64::try_from(id).ok(),
    }
}

/// auth-setup's answer to the iPhone's X25519 key `iphone`: the car's own,
/// then the coprocessor's certificate and its signature of both keys (their
/// SHA-1 for a 2.0 coprocessor, their SHA-256 otherwise), each after its
/// length as four bytes, big-endian. The signature is encrypted with
/// AES-128-CTR, its key and IV the SHA-1 of "AES-KEY" and of "AES-IV" with
/// the keys' shared secret.
pub fn auth_setup<R: Registers>(
    iphone: &[u8],
    coprocessor: &mut Coprocessor<R>,
) -> Result<Vec<u8>, String> {
    let ephemeral = Ephemeral::generate()?;
    let ours = ephemeral.public();
    let shared = ephemeral.shared(iphone)?;
    let digest = match coprocessor.protocol_major {
        2 => crypto::sha1(&[&ours, iphone]).to_vec(),
        _ => crypto::sha256(&[&ours, iphone]).to_vec(),
    };
    let certificate = coprocessor
        .certificate()
        .map_err(|e| format!("MFi certificate: {e}"))?;
    let signature = coprocessor
        .sign(&digest)
        .map_err(|e| format!("MFi signature: {e}"))?;
    let (mut key, mut iv) = ([0u8; 16], [0u8; 16]);
    key.copy_from_slice(&crypto::sha1(&[b"AES-KEY", &shared])[..16]);
    iv.copy_from_slice(&crypto::sha1(&[b"AES-IV", &shared])[..16]);
    let signature = crypto::aes_128_ctr(&key, &iv, &signature)?;
    let mut answer = ours;
    for part in [&certificate, &signature] {
        answer.extend((part.len() as u32).to_be_bytes());
        answer.extend_from_slice(part);
    }
    Ok(answer)
}

/// GET /info's answer for `car`, with LIVI's keys: the car and its tile,
/// its screen and input devices, the audio it takes, and what CarPlay may
/// ask of the screen and audio (modes). The iPhone leaves `display.margin` columns of its
/// screen black, half on each side, as Android Auto's margins: 160 on a 4:3
/// panel, so that it draws in the middle 640x480.
pub fn info(car: &Announcement, display: Display, codec: VideoCodec) -> Value {
    let mut entries = vec![
        ("sourceVersion", SOURCE_VERSION.into()),
        ("features", FEATURE_BITS.into()),
        ("statusFlags", 4.into()),
        ("model", "NavBridge".into()),
        ("manufacturer", "NavBridge".into()),
        ("name", car.name.as_str().into()),
        ("deviceID", car.device_id.as_str().into()),
        ("nightMode", false.into()),
        ("rightHandDrive", false.into()),
        ("oemIconVisible", true.into()),
        ("oemIconLabel", CAR_ICON_LABEL.into()),
        ("oemIcons", car_icons()),
        ("modes", modes()),
        ("audioLatencies", audio_latencies()),
        ("audioFormats", audio_formats()),
        (
            "extendedFeatures",
            vec!["vocoderInfo".into(), "enhancedRequestCarUI".into()].into(),
        ),
        ("displays", vec![screen(display)].into()),
        (
            "hidDevices",
            vec![
                hid_device(
                    TOUCH_UID,
                    "NavBridge Touchscreen",
                    touch_descriptor(SCREEN_PIXELS),
                ),
                hid_device(KNOB_UID, "NavBridge Knob", KNOB_DESCRIPTOR.to_vec()),
                hid_device(MEDIA_UID, "NavBridge Media", MEDIA_DESCRIPTOR.to_vec()),
                hid_device(
                    TELEPHONY_UID,
                    "NavBridge Telephony",
                    TELEPHONY_DESCRIPTOR.to_vec(),
                ),
            ]
            .into(),
        ),
    ];
    // The top-level dictionary advertises HEVC in addition to baseline AVC.
    if codec == VideoCodec::H265 {
        entries.push(("hevcInfo", dict([])));
    }
    if let Some(bluetooth) = &car.bluetooth {
        entries.push(("bluetoothIDs", vec![bluetooth.as_str().into()].into()));
    }
    dict(entries)
}

/// The car's tile's icons, drawn as they are.
fn car_icons() -> Value {
    CAR_ICONS
        .iter()
        .map(|&(size, png)| {
            dict([
                ("imageData", Value::Data(png.to_vec())),
                ("widthPixels", size.into()),
                ("heightPixels", size.into()),
                ("prerendered", true.into()),
            ])
        })
        .collect::<Vec<_>>()
        .into()
}

/// The screen (resource 1) and audio (2), which CarPlay and the car take
/// and lend each other, and the apps' states.
fn modes() -> Value {
    let resource = |id: i32| {
        dict([
            ("resourceID", id.into()),
            ("transferType", 1.into()),
            ("transferPriority", 100.into()),
            ("takeConstraint", 100.into()),
            ("borrowConstraint", 100.into()),
            ("unborrowConstraint", 100.into()),
        ])
    };
    let app_states = vec![
        dict([("appStateID", 2.into()), ("state", false.into())]),
        dict([("appStateID", 1.into()), ("speechMode", (-1).into())]),
        dict([("appStateID", 3.into()), ("state", false.into())]),
    ];
    dict([
        ("resources", vec![resource(1), resource(2)].into()),
        ("appStates", app_states.into()),
    ])
}

/// No latency of the car's own, for each stream and kind of audio LIVI
/// names.
fn audio_latencies() -> Value {
    [
        (MAIN_AUDIO, None),
        (MAIN_AUDIO, Some("default")),
        (MAIN_AUDIO, Some("media")),
        (MAIN_AUDIO, Some("telephony")),
        (MAIN_AUDIO, Some("speechRecognition")),
        (MAIN_AUDIO, Some("alert")),
        (ALT_AUDIO, None),
        (ALT_AUDIO, Some("default")),
        (MAIN_HIGH_AUDIO, Some("default")),
    ]
    .into_iter()
    .map(|(kind, audio_type)| {
        let mut entries = vec![
            ("type", kind.into()),
            ("inputLatencyMicros", 0.into()),
            ("outputLatencyMicros", 0.into()),
        ];
        if let Some(audio_type) = audio_type {
            entries.push(("audioType", audio_type.into()));
        }
        dict(entries)
    })
    .collect::<Vec<_>>()
    .into()
}

/// The audio the car takes, as LIVI's: wireless CarPlay wants compressed
/// audio (Apple, WWDC 2016), so Opus beside PCM for speech, calls, alerts
/// and prompts, both ways, and AAC-LC for buffered media (102).
fn audio_formats() -> Value {
    let pcm = PCM_VOICE | PCM_48K_MONO | PCM_48K_STEREO;
    let pcm_mono = PCM_VOICE_MONO | PCM_48K_MONO;
    let format = |kind: i128, audio_type: &str, output: i32, input: Option<i32>| {
        let mut entries = vec![
            ("type", kind.into()),
            ("audioType", audio_type.into()),
            ("audioOutputFormats", output.into()),
        ];
        if let Some(input) = input {
            entries.push(("audioInputFormats", input.into()));
        }
        dict(entries)
    };
    vec![
        format(MAIN_AUDIO, "compatibility", pcm, Some(pcm_mono)),
        format(ALT_AUDIO, "compatibility", pcm, None),
        format(MAIN_AUDIO, "default", pcm | OPUS, Some(pcm_mono | OPUS)),
        format(MAIN_AUDIO, "alert", pcm | OPUS, None),
        format(MAIN_AUDIO, "media", PCM_48K_STEREO, None),
        format(
            MAIN_AUDIO,
            "telephony",
            pcm_mono | OPUS,
            Some(pcm_mono | OPUS),
        ),
        format(
            MAIN_AUDIO,
            "speechRecognition",
            pcm_mono | OPUS,
            Some(pcm_mono | OPUS),
        ),
        format(ALT_AUDIO, "default", pcm | OPUS, None),
        format(MAIN_HIGH_AUDIO, "media", AAC_LC_48K_STEREO, None),
    ]
    .into()
}

/// The screen; with a `margin`, the view area the iPhone draws in: the
/// middle of the screen, between the margin's halves, as LIVI describes a
/// view area.
fn screen(display: Display) -> Value {
    let Display { margin, dpi } = display;
    let (width, height) = SCREEN_PIXELS;
    let (width_mm, height_mm) = display.millimetres();
    info!(
        dpi,
        width_mm, height_mm, "CarPlay: the screen's size, by the UI size"
    );
    let mut entries = vec![
        ("uuid", SCREEN_UUID.into()),
        ("type", MAIN_SCREEN.into()),
        ("maxFPS", SCREEN_FPS.into()),
        ("widthPixels", width.into()),
        ("heightPixels", height.into()),
        ("widthPhysical", width_mm.into()),
        ("heightPhysical", height_mm.into()),
        ("features", SCREEN_FEATURES.into()),
        ("primaryInputDevice", PRIMARY_INPUT.into()),
        ("cornerMasks", false.into()),
        ("adjacentViewAreas", Vec::new().into()),
    ];
    if margin > 0 {
        let view = dict([
            (
                "widthPixels",
                u32::from(width).saturating_sub(margin).into(),
            ),
            ("heightPixels", height.into()),
            ("originXPixels", (margin / 2).into()),
            ("originYPixels", 0u32.into()),
            ("viewAreaTransitionControl", false.into()),
            ("viewAreaSupportsFocusTransfer", false.into()),
        ]);
        entries.push(("viewAreas", vec![view].into()));
        entries.push(("initialViewArea", 0u32.into()));
    }
    dict(entries)
}

fn hid_device(uid: u32, name: &str, descriptor: Vec<u8>) -> Value {
    dict([
        ("uuid", format!("{uid:x}").into()),
        ("name", name.into()),
        ("hidProductID", 1.into()),
        ("hidVendorID", 2.into()),
        ("hidCountryCode", 0.into()),
        ("displayUUID", SCREEN_UUID.into()),
        ("hidDescriptor", Value::Data(descriptor)),
    ])
}

/// A touch screen of [`TOUCH_CONTACTS`] fingers, each a contact index, a
/// touch bit and its X and Y in the screen's pixels: a report of six bytes
/// a finger.
pub fn touch_descriptor((width, height): (u16, u16)) -> Vec<u8> {
    let [x_low, x_high] = width.to_le_bytes();
    let [y_low, y_high] = height.to_le_bytes();
    #[rustfmt::skip]
    let finger = [
        0x05, 0x0D, // Usage Page (Digitizer)
        0x09, 0x22, // Usage (Finger)
        0xA1, 0x02, // Collection (Logical)
        0x09, 0x38, //   Usage (Transducer Index)
        0x75, 0x08, 0x95, 0x01, 0x81, 0x02, //   8 bits, Input (Data, Variable, Absolute)
        0x15, 0x00, 0x25, 0x01, //   Logical Minimum (0), Maximum (1)
        0x09, 0x33, //   Usage (Touch)
        0x75, 0x01, 0x95, 0x01, 0x81, 0x02, //   1 bit, Input
        0x95, 0x07, 0x81, 0x03, //   7 bits, Input (Constant)
        0x05, 0x01, //   Usage Page (Generic Desktop)
        0x26, x_low, x_high, //   Logical Maximum (the width)
        0x09, 0x30, //   Usage (X)
        0x75, 0x10, 0x95, 0x01, 0x81, 0x02, //   16 bits, Input
        0x26, y_low, y_high, //   Logical Maximum (the height)
        0x09, 0x31, //   Usage (Y)
        0x81, 0x02, //   Input
        0xC0, // End Collection
    ];
    // Digitizer, Touch Screen, Collection (Application).
    let mut descriptor = vec![0x05, 0x0D, 0x09, 0x04, 0xA1, 0x01];
    for _ in 0..TOUCH_CONTACTS {
        descriptor.extend_from_slice(&finger);
    }
    descriptor.push(0xC0);
    descriptor
}
