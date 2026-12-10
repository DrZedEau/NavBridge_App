//! The carrier board's USB protocol, protocol 1, as NavBridge_CM4's
//! firmware/PROTOCOL.md gives it. The board's microcontroller decodes the
//! car's I-Bus and sends what happens there as named events, one line each:
//! "EVT IGN state=on", "EVT BTN name=knob_right phase=press steps=2". Each of
//! NavBridge's commands, "HELLO 1", "PDC ON", gets one reply, in the order
//! sent: "OK PDC state=on", or "ERR PDC syntax".
//!
//! After their first words, lines are `key=value` fields, in any order. A
//! value has no spaces, except a text field's, which is the line's last and
//! runs to its end ("value=+3 dB"); "-" is a value the board does not know.
//! What NavBridge does not know, a topic, a field or a choice, it skips, so
//! that either side can add some without breaking the other.
use navbridge_common::{Changer, Ignition, PdcDistances, Picture};
use serde::{de::value::StrDeserializer, Deserialize};

/// The protocol NavBridge speaks, which "HELLO" asks for.
pub const PROTOCOL: u32 = 1;

/// One of the board's lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line<'a> {
    /// A command was done: "OK PDC state=on".
    Ok {
        command: &'a str,
        fields: Fields<'a>,
    },
    /// A command was not: "ERR TIME range".
    Err {
        command: &'a str,
        code: &'a str,
        fields: Fields<'a>,
    },
    /// "EVT IGN state=on".
    Event { topic: &'a str, fields: Fields<'a> },
    /// The raw frames the board sends after "IBUS MONITOR ON", for a
    /// terminal; NavBridge never asks for them.
    Debug,
    /// Anything else, such as what a protocol 0 firmware says: its reply to
    /// a command it does not know, "ERROR unknown command", or a frame,
    /// "IBUS1 RX 7323494 8004BF110329".
    Other(&'a str),
}

/// Reads one line, without its end.
pub fn parse(line: &str) -> Line<'_> {
    let line = line.trim_end_matches(['\r', '\n']);
    let (kind, rest) = word(line);
    match kind {
        "OK" => match word(rest) {
            ("", _) => Line::Other(line),
            (command, rest) => Line::Ok {
                command,
                fields: Fields::parse(rest, None),
            },
        },
        "ERR" => {
            let (command, rest) = word(rest);
            let (code, rest) = word(rest);
            if code.is_empty() {
                return Line::Other(line);
            }
            Line::Err {
                command,
                code,
                fields: Fields::parse(rest, Some("text")),
            }
        }
        "EVT" => match word(rest) {
            ("", _) => Line::Other(line),
            (topic, rest) => Line::Event {
                topic,
                // The only event with a text field.
                fields: Fields::parse(rest, (topic == "MENU_SET").then_some("value")),
            },
        },
        "DBG" => Line::Debug,
        _ => Line::Other(line),
    }
}

/// The first word, and what follows the space after it.
fn word(text: &str) -> (&str, &str) {
    let text = text.trim_start_matches(' ');
    text.split_once(' ').unwrap_or((text, ""))
}

/// A line's `key=value` fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fields<'a>(Vec<(&'a str, &'a str)>);

impl<'a> Fields<'a> {
    /// `text` is the key whose value, if the line has it, runs to its end.
    /// A word that is not `key=value` is skipped.
    fn parse(mut rest: &'a str, text: Option<&str>) -> Self {
        let mut fields = Vec::new();
        loop {
            rest = rest.trim_start_matches(' ');
            let (field, next) = rest.split_once(' ').unwrap_or((rest, ""));
            if field.is_empty() {
                break;
            }
            if let Some((key, value)) = field.split_once('=') {
                if Some(key) == text {
                    fields.push((key, &rest[key.len() + 1..]));
                    break;
                }
                fields.push((key, value));
            }
            rest = next;
        }
        Self(fields)
    }

    /// The value as sent, "-" included.
    pub fn get(&self, key: &str) -> Option<&'a str> {
        self.0
            .iter()
            .find(|(name, _)| *name == key)
            .map(|&(_, value)| value)
    }

    /// The value, unless the board does not know it.
    fn known(&self, key: &str) -> Option<&'a str> {
        self.get(key).filter(|&value| value != "-")
    }

    fn number<T: std::str::FromStr>(&self, key: &str) -> Option<T> {
        self.known(key)?.parse().ok()
    }

    /// "on" or "off".
    fn flag(&self, key: &str) -> Option<bool> {
        match self.get(key)? {
            "on" => Some(true),
            "off" => Some(false),
            _ => None,
        }
    }
}

/// What the firmware has of protocol 1's optional parts: "caps=" in its reply
/// to "HELLO". NavBridge uses a command or an event only if its part is there.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Caps {
    /// "PDC ON" and "PDC OFF", and the PDC's distances.
    pub pdc: bool,
    /// "TIME", which sets the car's clock.
    pub clock: bool,
    /// The CD changer menu, which NavBridge fills.
    pub menu: bool,
    /// The CD changer emulator's events.
    pub changer: bool,
    /// The raw frames, "IBUS MONITOR".
    pub monitor: bool,
}

impl Caps {
    /// The comma-separated names; those NavBridge does not know are skipped.
    pub fn parse(list: &str) -> Self {
        let mut caps = Self::default();
        for name in list.split(',') {
            match name {
                "pdc" => caps.pdc = true,
                "clock" => caps.clock = true,
                "menu" => caps.menu = true,
                "changer" => caps.changer = true,
                "monitor" => caps.monitor = true,
                _ => {}
            }
        }
        caps
    }
}

/// The board's reply to "HELLO 1".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello<'a> {
    pub protocol: Option<u32>,
    pub firmware: Option<&'a str>,
    pub board: Option<&'a str>,
    pub caps: Caps,
}

impl<'a> Hello<'a> {
    pub fn new(fields: &Fields<'a>) -> Self {
        Self {
            protocol: fields.number("proto"),
            firmware: fields.known("fw"),
            board: fields.known("board"),
            caps: Caps::parse(fields.get("caps").unwrap_or_default()),
        }
    }
}

/// What the board says happened in the car, for the events NavBridge uses.
/// The state events carry their whole topic, each field `None` while the
/// board does not know it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Ignition(Option<Ignition>),
    /// Road speed in steps of 2 km/h, engine speed in steps of 100 rpm.
    Speed {
        kmh: Option<u16>,
        rpm: Option<u16>,
    },
    /// Degrees Celsius.
    Temperatures {
        outside: Option<i8>,
        coolant: Option<i8>,
    },
    /// The cluster's on-board computer, as it shows them: the range left, in
    /// km, and the average consumption ("Consumption 1"), in tenths of a
    /// litre per 100 km; `None` while it shows dashes, or another unit.
    Obc {
        range_km: Option<u16>,
        consumption_dl: Option<u16>,
    },
    /// The handbrake is pulled, and the gearbox, manual or automatic, is in
    /// reverse.
    Sensors {
        handbrake: Option<bool>,
        reverse: Option<bool>,
    },
    /// The headlights' low beam.
    Lights {
        low_beam: Option<bool>,
    },
    /// Whether the board asks the PDC, and its sensors' distances while it
    /// does, once all of them have come.
    Pdc {
        state: Option<PdcState>,
        distances: Option<PdcDistances>,
    },
    /// The picture the display shows.
    Picture(Option<Picture>),
    /// The CD changer emulator, which stays off in a car with a real one.
    Changer(Option<Changer>),
    /// A car button, while the display shows NavBridge's picture.
    Button(Press),
    /// After "TIME": the car's clock was set at `at`, or the board's I-Bus
    /// queue was full.
    Clock {
        result: Option<ClockResult>,
        at: Option<String>,
    },
    /// NavBridge was chosen in the CD changer menu: the picture is the Pi's.
    MenuOpen,
    /// The menu shows this section: send its values.
    MenuGet {
        section: String,
    },
    /// Apply this choice made in the menu, then send the value as it is.
    MenuSet {
        key: String,
        value: String,
    },
}

/// The board's PDC: off, on ("PDC ON") but not asking, or asking, in reverse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdcState {
    Off,
    On,
    Asking,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockResult {
    /// The car's clock got its frames.
    Sent,
    /// The board's I-Bus queue was full: not set.
    Busy,
}

/// The event an "EVT" line says, if NavBridge uses it. A button NavBridge
/// does not know gives none.
pub fn event(topic: &str, fields: &Fields) -> Option<Event> {
    Some(match topic {
        "IGN" => Event::Ignition(match fields.get("state")? {
            "off" => Some(Ignition::Off),
            "acc" => Some(Ignition::Accessory),
            "on" => Some(Ignition::On),
            "start" => Some(Ignition::Starting),
            _ => None,
        }),
        "SPEED" => Event::Speed {
            kmh: fields.number("kmh"),
            rpm: fields.number("rpm"),
        },
        "TEMP" => Event::Temperatures {
            outside: fields.number("outside"),
            coolant: fields.number("coolant"),
        },
        "OBC" => Event::Obc {
            range_km: fields.number("range"),
            consumption_dl: fields.number("consumption"),
        },
        "SENSORS" => Event::Sensors {
            handbrake: fields.flag("handbrake"),
            reverse: fields.flag("reverse"),
        },
        "LIGHTS" => Event::Lights {
            low_beam: fields.flag("low"),
        },
        "PDC" => {
            let all = |keys: [&str; 4]| -> Option<[u8; 4]> {
                let [a, b, c, d] = keys.map(|key| fields.number::<u8>(key));
                Some([a?, b?, c?, d?])
            };
            Event::Pdc {
                state: match fields.get("state") {
                    Some("off") => Some(PdcState::Off),
                    Some("on") => Some(PdcState::On),
                    Some("asking") => Some(PdcState::Asking),
                    _ => None,
                },
                distances: all(["fl", "flc", "frc", "fr"])
                    .zip(all(["rl", "rlc", "rrc", "rr"]))
                    .map(|(front, rear)| PdcDistances { front, rear }),
            }
        }
        "RGB" => Event::Picture(match fields.get("source") {
            Some("rpi") => Some(Picture::Pi),
            Some("nav") => Some(Picture::Navigation),
            _ => None,
        }),
        "CHANGER" => Event::Changer(match fields.get("state") {
            Some("off") => Some(Changer::Off),
            Some("wait") => Some(Changer::Waiting),
            Some("on") => Some(Changer::Emulated),
            Some("real") => Some(Changer::Real),
            _ => None,
        }),
        "BTN" => Event::Button(Press {
            button: Button::deserialize(StrDeserializer::<serde::de::value::Error>::new(
                fields.get("name")?,
            ))
            .ok()?,
            phase: match fields.get("phase") {
                Some("press") => Phase::Press,
                Some("hold") => Phase::Hold,
                Some("release") => Phase::Release,
                _ => return None,
            },
            steps: fields.number("steps").unwrap_or(1),
        }),
        "CLOCK" => Event::Clock {
            result: match fields.get("result") {
                Some("sent") => Some(ClockResult::Sent),
                Some("busy") => Some(ClockResult::Busy),
                _ => None,
            },
            at: fields.known("at").map(str::to_owned),
        },
        "MENU_OPEN" => Event::MenuOpen,
        "MENU_GET" => Event::MenuGet {
            section: fields.get("section")?.to_owned(),
        },
        "MENU_SET" => Event::MenuSet {
            key: fields.get("key")?.to_owned(),
            value: fields.get("value")?.to_owned(),
        },
        _ => return None,
    })
}

/// A button on the board monitor or the steering wheel, by the name
/// core.toml's [ibus.buttons] gives it, which the board's "EVT BTN" sends:
/// those the board leaves to NavBridge while its picture shows. The others
/// (telephone, AM, FM, MODE, RADIO, TONE, SELECT and INFO) switch the
/// picture, and the board keeps them: NavBridge has no name for them, and
/// they cannot be bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Button {
    #[serde(rename = "preset_1")]
    Preset1,
    #[serde(rename = "preset_2")]
    Preset2,
    #[serde(rename = "preset_3")]
    Preset3,
    #[serde(rename = "preset_4")]
    Preset4,
    #[serde(rename = "preset_5")]
    Preset5,
    #[serde(rename = "preset_6")]
    Preset6,
    /// The panel's arrows, > and <.
    Next,
    Previous,
    Menu,
    Clock,
    /// The tape's direction key, ⇄.
    TapeDirection,
    KnobPress,
    KnobLeft,
    KnobRight,
    /// The steering wheel's + and -, send/end, and R/T.
    WheelNext,
    WheelPrevious,
    WheelSendEnd,
    WheelRt,
}

/// A button's event: pressed, still held (repeated while it is), or
/// released.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Press,
    Hold,
    Release,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Press {
    pub button: Button,
    pub phase: Phase,
    /// Detents the knob turned; 1 for a button.
    pub steps: u8,
}
