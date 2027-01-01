//! The CD changer menu, which the carrier board draws on the factory screen
//! (MODE, then the CD changer) and NavBridge fills. The board asks for a
//! section's values as it opens, then every 2 seconds while it shows; a
//! choice made there comes as the value to apply, which NavBridge applies and
//! saves to settings.toml, then answers with the value as it now is. Beside
//! the files, NavBridge's settings change only here, phones pair and wireless
//! mode switches: the UI's own menu and the settings page that
//! navbridge-helper serves make the same choices.
//!
//! Sections, keys and values are spelled as the board's firmware/protocol.md
//! gives them. For REVERSE, BODY_TYPE, GNSS_RATE, UI_SIZE, CODEC and THEME the
//! board sends `Next` and shows what comes back: their choices are only here.
use crate::services::audio::mixer::Gain;
use crate::services::ibus::MenuRequest;
use crate::{ipc::IpcServer, Core};
use navbridge_common::{
    AspectRatio, CarModel, CodecChoice, GnssStatus, MenuChoice, PairedPhone, PhoneId, ReverseView,
    ServerEvent, Setting, SettingKind, Theme, UiSize, CALL_VOLUME_DB,
};
use std::sync::OnceLock;
use std::time::Instant;
use tracing::{debug, info, warn};

/// A setting chosen in the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Choice {
    /// What the screen shows while the car is in reverse.
    ReverseView(ReverseView),
    /// The UI's shape, from its next start.
    AspectRatio(AspectRatio),
    /// Whether the core asks the board for NavBridge's picture when it next
    /// starts.
    AutoSwitch(bool),
    /// The car the PDC's page draws.
    CarModel(CarModel),
    /// The UI's colours.
    Theme(Theme),
    /// The GNSS receiver's fixes per second.
    GnssRate(u32),
    Volume(u8),
    Microphone(u8),
    CallVolume(i8),
    /// How large the phone draws its interface: its session starts again in
    /// it.
    UiSize(UiSize),
    VideoCodec(CodecChoice),
    /// Opens Bluetooth pairing, or closes it before its time.
    Pairing(bool),
    Disconnect(PhoneId),
    Forget(PhoneId),
    /// The one phone called for wireless mode, or every paired one.
    Prefer(Option<PhoneId>),
    /// Wireless Android Auto: the hotspot, and Bluetooth calling the phones.
    Wireless(bool),
}

const PHONE_KEYS: &[&str] = &["PAIRING", "PHONE1", "PHONE2", "PHONE3", "PHONE4"];

/// Each section's keys, in the board's order.
const SECTIONS: [(&str, &[&str]); 7] = [
    (
        "SETTINGS",
        &["REVERSE", "BODY_TYPE", "AUTO_SWITCH", "GNSS_RATE"],
    ),
    ("AUDIO", &["SPEAKERS", "MIC", "CALLS"]),
    ("VIDEO", &["UI_SIZE", "CODEC", "FORMAT", "THEME"]),
    ("GNSS", &["FIX", "SATS", "LAT", "LON"]),
    ("SYSTEM", &["MODEL", "CPU", "TEMP", "RAM"]),
    ("PHONES", PHONE_KEYS),
    ("WIRELESS", &["WIRELESS", "PASSWORD"]),
];

/// The settings page's settings, in its order: every setting of the menu.
const PAGE_KEYS: [&str; 12] = [
    "AUTO_SWITCH",
    "REVERSE",
    "BODY_TYPE",
    "GNSS_RATE",
    "SPEAKERS",
    "MIC",
    "CALLS",
    "UI_SIZE",
    "CODEC",
    "FORMAT",
    "THEME",
    "WIRELESS",
];

/// The board sends only PHONE1..PHONE4 back. Keep a row assigned to its
/// original device across polls, even when the device disappears. A later
/// action on an empty row must never reach a replacement phone.
#[derive(Default)]
pub(crate) struct BoardPhones {
    rows: Vec<(PhoneId, Option<String>)>,
}

impl BoardPhones {
    fn refresh(&mut self, phones: Vec<PairedPhone>) {
        for (id, name) in &mut self.rows {
            *name = phones
                .iter()
                .find(|phone| phone.id == *id)
                .map(|phone| phone.name.clone());
        }
        for phone in phones {
            if self.rows.len() == PHONE_KEYS.len() - 1 {
                break;
            }
            if !self.rows.iter().any(|(id, _)| *id == phone.id) {
                self.rows.push((phone.id, Some(phone.name)));
            }
        }
    }

    fn choice(&self, key: &str, value: &str) -> Option<Choice> {
        let Some(index) = phone_index(key) else {
            return choice(key, value);
        };
        let (id, Some(_)) = self.rows.get(index)? else {
            return None;
        };
        match value {
            "Disconnect" => Some(Choice::Disconnect(id.clone())),
            "Forget" => Some(Choice::Forget(id.clone())),
            _ => None,
        }
    }
}

impl Core {
    /// Answers the CD changer menu. Returns whether a setting changed, which
    /// the UI should see at once.
    pub(crate) fn menu(&mut self, request: MenuRequest, server: &mut IpcServer) -> bool {
        match request {
            // The board shows NavBridge's picture.
            MenuRequest::Open => {
                self.board_phones.rows.clear();
                info!("NavBridge chosen in the CD changer menu");
                self.projection.resume_session();
                false
            }
            MenuRequest::Get { section } => {
                // Listed again for the next request, 2 s on: phones paired
                // from bluetoothctl show up then.
                if section == "PHONES" {
                    self.bluetooth.list_phones();
                    self.board_phones.refresh(self.bluetooth.phones());
                } else {
                    self.board_phones.rows.clear();
                }
                match SECTIONS.iter().find(|(name, _)| *name == section) {
                    Some((_, keys)) => {
                        for key in *keys {
                            self.ibus.menu_value(key, &self.menu_value(key));
                        }
                    }
                    None => debug!(section, "a CD changer menu section NavBridge does not know"),
                }
                false
            }
            MenuRequest::Set { key, value } => {
                let value = if value == "Next" {
                    next(&key, &self.menu_value(&key)).unwrap_or(value)
                } else {
                    value
                };
                let choice = self.board_phones.choice(&key, &value);
                let changed = choice.is_some();
                let value = self.set(&key, &value, choice, "the CD changer menu", server);
                self.ibus.menu_value(&key, &value);
                changed
            }
        }
    }

    /// Applies the choice that `value` is for `key`, if any, made in `place`.
    /// Returns the key's value as it is now, changed or not.
    fn set(
        &mut self,
        key: &str,
        value: &str,
        choice: Option<Choice>,
        place: &str,
        server: &mut IpcServer,
    ) -> String {
        let readback = match choice {
            // The mixer's thread sets them: as asked, which its snapshot
            // shows a moment later.
            Some(Choice::Volume(percent) | Choice::Microphone(percent))
                if self.menu_value(key) != "-" =>
            {
                Some(format!("{}%", percent.min(100)))
            }
            _ => None,
        };
        match choice {
            Some(choice) => {
                info!(key, value, "a choice in {place}");
                self.apply(choice, server);
            }
            None => warn!(key, value, "a choice in {place} NavBridge does not know"),
        }
        readback.unwrap_or_else(|| self.menu_value(key))
    }

    /// Sends the settings page every setting it has.
    pub(crate) fn list_settings(&self, server: &mut IpcServer) {
        let settings = PAGE_KEYS.map(|key| setting(key, self.menu_value(key)));
        server.broadcast_event(ServerEvent::Settings {
            settings: settings.into(),
        });
    }

    /// A choice on the settings page, answered with every setting. Only its
    /// own settings are taken from it.
    pub(crate) fn set_from_page(&mut self, key: &str, value: &str, server: &mut IpcServer) {
        let choice = PAGE_KEYS
            .contains(&key)
            .then(|| choice(key, value))
            .flatten();
        let now = self.set(key, value, choice, "the settings page", server);
        let settings = PAGE_KEYS.map(|other| {
            let value = if other == key {
                now.clone()
            } else {
                self.menu_value(other)
            };
            setting(other, value)
        });
        server.broadcast_event(ServerEvent::Settings {
            settings: settings.into(),
        });
    }

    /// A choice in the UI's own menu, in a car with a real CD changer, or on
    /// the settings page: as the same choice in the CD changer menu.
    pub(crate) fn choose(&mut self, choice: MenuChoice, server: &mut IpcServer) {
        let choice = match choice {
            MenuChoice::Pairing(on) => Choice::Pairing(on),
            MenuChoice::Wireless(on) => Choice::Wireless(on),
            MenuChoice::Disconnect(id) => Choice::Disconnect(id),
            MenuChoice::Forget(id) => Choice::Forget(id),
            MenuChoice::Prefer(id) => Choice::Prefer(id),
        };
        info!(?choice, "a choice in the UI's menu or the settings page");
        self.apply(choice, server);
    }

    /// Applies a choice, and keeps a setting in settings.toml.
    fn apply(&mut self, choice: Choice, server: &mut IpcServer) {
        match choice {
            // The camera starts or stops with its view, at once.
            Choice::ReverseView(view) => {
                info!(?view, "the screen in reverse");
                self.settings.update(|saved| saved.reverse_view = view);
                self.ibus.set_pdc(view == ReverseView::Pdc);
                if (view == ReverseView::Camera) != self.camera.is_some() {
                    self.camera = self.start_camera(view);
                }
            }
            // At once: the UI lays itself out in it and says its new size,
            // which starts the phone's session again with its margins.
            Choice::AspectRatio(aspect_ratio) => {
                info!(?aspect_ratio, "UI aspect ratio, at once");
                self.settings
                    .update(|saved| saved.aspect_ratio = Some(aspect_ratio));
                server.choose_aspect_ratio(aspect_ratio);
            }
            // For the next start: the picture shown now stays.
            Choice::AutoSwitch(enabled) => {
                info!(enabled, "automatic switch to NavBridge's picture at start");
                self.settings.update(|saved| saved.auto_switch = enabled);
            }
            Choice::CarModel(model) => {
                info!(?model, "the car the PDC's page draws");
                self.settings.update(|saved| saved.car_model = model);
            }
            // The UI takes it from the next snapshot.
            Choice::Theme(theme) => {
                info!(?theme, "the UI's colours");
                self.settings.update(|saved| saved.theme = theme);
            }
            Choice::GnssRate(hz) => {
                info!(hz, "GNSS fixes per second");
                self.settings.update(|saved| saved.gnss_rate_hz = Some(hz));
                self.gnss.set_rate(hz);
            }
            Choice::Volume(percent) => self.system.set_gain(Gain::Speaker, percent),
            Choice::Microphone(percent) => self.system.set_gain(Gain::Microphone, percent),
            Choice::CallVolume(db) => {
                if let Some(calls) = &self.calls {
                    let db = calls.set_volume(db);
                    info!(db, "call volume");
                    self.call_volume.set(db, Instant::now());
                }
            }
            Choice::UiSize(size) => {
                info!(?size, dpi = size.dpi(), "the size of the phone's interface");
                self.projection.set_ui_size(size);
                server.set_media_dpi(size.dpi());
            }
            Choice::VideoCodec(codec) => {
                info!(?codec, "projection video codec selected");
                self.projection.set_codec(codec);
            }
            Choice::Pairing(true) => self.bluetooth.start_pairing(),
            Choice::Pairing(false) => self.bluetooth.stop_pairing(),
            // The phone stays paired. Its wireless session, if it has one,
            // ends with its Bluetooth: the phone would only start it again.
            // An iPhone's CarPlay session ends in the Bluetooth service.
            Choice::Disconnect(id) => match self.bluetooth.disconnect(&id) {
                Some(true) => self.projection.disconnect_wireless(),
                Some(false) => {}
                None => debug!("selected phone no longer paired, ignoring Disconnect"),
            },
            // Unpaired, the phone can start nothing again until it pairs
            // anew; its wireless session, if it has one, ends.
            Choice::Forget(id) => match self.bluetooth.forget(&id) {
                Some(true) => self.projection.disconnect_wireless(),
                Some(false) => {}
                None => debug!("selected phone no longer paired, ignoring Forget"),
            },
            // From the next call on: a session or a call under way stays.
            Choice::Prefer(id) => match self.bluetooth.prefer(id.as_ref()) {
                Some(address) => {
                    info!(?address, "the phone called for wireless mode");
                    self.settings.update(|saved| saved.default_phone = address);
                }
                None => debug!("selected phone no longer paired, ignoring Prefer"),
            },
            Choice::Wireless(enabled) => {
                info!(enabled, "wireless Android Auto");
                self.wifi.set_enabled(enabled);
                // Preserve both transitions even if the user switches off
                // and on again between two snapshots.
                self.follow_wireless();
            }
        }
    }

    /// A key's value as the menu shows it; "-" when there is none.
    fn menu_value(&self, key: &str) -> String {
        let saved = self.settings.saved();
        let none = || "-".to_string();
        match key {
            "REVERSE" => saved.reverse_view.name().into(),
            "FORMAT" => saved.aspect_ratio.unwrap_or_default().name().into(),
            "AUTO_SWITCH" => on_off(saved.auto_switch).into(),
            "BODY_TYPE" => saved.car_model.name().into(),
            "THEME" => saved.theme.name().into(),
            // Without a choice, the receiver's own, as GPSD reports it.
            "GNSS_RATE" => saved
                .gnss_rate_hz
                .map(f64::from)
                .or(self.gnss.snapshot().rate_hz)
                .map_or_else(none, hertz),
            "SPEAKERS" => percent(self.system.snapshot().audio.volume_percent),
            "MIC" => percent(self.system.snapshot().audio.microphone_percent),
            "CALLS" => self
                .calls
                .as_ref()
                .map_or_else(none, |calls| decibels(calls.volume())),
            "UI_SIZE" => ui_size(self.projection.snapshot().dpi),
            "CODEC" => codec(self.projection.snapshot().codec).into(),
            "FIX" => fix(self.gnss.snapshot().status).into(),
            "SATS" => self
                .gnss
                .snapshot()
                .satellites
                .map_or_else(none, |sats| format!("{}/{}", sats.used, sats.visible)),
            "LAT" => self
                .gnss
                .snapshot()
                .position
                .map_or_else(none, |at| format!("{:.5}", at.latitude)),
            "LON" => self
                .gnss
                .snapshot()
                .position
                .map_or_else(none, |at| format!("{:.5}", at.longitude)),
            "MODEL" => model().into(),
            "CPU" => self
                .system
                .snapshot()
                .cpu_percent
                .map_or_else(none, |cpu| format!("{cpu:.0}%")),
            "TEMP" => self
                .system
                .snapshot()
                .cpu_temp_c
                .map_or_else(none, |temp| format!("{temp:.0} C")),
            "RAM" => self
                .system
                .snapshot()
                .memory
                .map_or_else(none, |memory| gigabytes(memory.used_kib, memory.total_kib)),
            "PAIRING" => seconds(self.bluetooth.pairing_left()),
            "WIRELESS" => on_off(self.wifi.state().enabled).into(),
            // Until wireless mode is first on, there is no hotspot yet.
            "PASSWORD" => self.wifi.state().password.unwrap_or_else(none),
            key => phone_index(key)
                .and_then(|index| self.board_phones.rows.get(index))
                .and_then(|(_, name)| name.clone())
                .unwrap_or_else(none),
        }
    }
}

/// The setting a choice made in the menu sets, if NavBridge knows it.
fn choice(key: &str, value: &str) -> Option<Choice> {
    Some(match key {
        "REVERSE" => Choice::ReverseView(ReverseView::ALL.into_iter().find(|v| v.name() == value)?),
        "FORMAT" => Choice::AspectRatio(
            [AspectRatio::Wide, AspectRatio::FourThree]
                .into_iter()
                .find(|a| a.name() == value)?,
        ),
        "AUTO_SWITCH" => {
            Choice::AutoSwitch([false, true].into_iter().find(|&on| on_off(on) == value)?)
        }
        "BODY_TYPE" => Choice::CarModel(CarModel::ALL.into_iter().find(|m| m.name() == value)?),
        "THEME" => Choice::Theme(Theme::ALL.into_iter().find(|t| t.name() == value)?),
        "GNSS_RATE" => Choice::GnssRate(
            GNSS_RATES
                .into_iter()
                .find(|&hz| hertz(hz.into()) == value)?,
        ),
        "SPEAKERS" => Choice::Volume(value.strip_suffix('%')?.parse().ok()?),
        "MIC" => Choice::Microphone(value.strip_suffix('%')?.parse().ok()?),
        "CALLS" => Choice::CallVolume(value.strip_suffix("dB")?.trim().parse().ok()?),
        "UI_SIZE" => Choice::UiSize(UiSize::ALL.into_iter().find(|s| s.name() == value)?),
        "CODEC" => Choice::VideoCodec(CODECS.into_iter().find(|&c| codec(c) == value)?),
        "PAIRING" => Choice::Pairing([false, true].into_iter().find(|&on| on_off(on) == value)?),
        "WIRELESS" => Choice::Wireless([false, true].into_iter().find(|&on| on_off(on) == value)?),
        _ => return None,
    })
}

/// The menu's GNSS rates, in fixes per second.
const GNSS_RATES: [u32; 4] = [1, 2, 5, 10];
const CODECS: [CodecChoice; 3] = [CodecChoice::H264, CodecChoice::H265, CodecChoice::Auto];

/// For the board's `Next`: the choice after `current`, or the first after the
/// last or a value not in the list, such as a GNSS rate of the receiver's own.
/// None for a key whose choices the board has.
fn next(key: &str, current: &str) -> Option<String> {
    const STEPPED: [&str; 6] = [
        "REVERSE",
        "BODY_TYPE",
        "GNSS_RATE",
        "UI_SIZE",
        "CODEC",
        "THEME",
    ];
    if !STEPPED.contains(&key) {
        return None;
    }
    let choices = choices(key);
    let after = choices
        .iter()
        .position(|c| c == current)
        .map_or(0, |at| at + 1);
    choices.into_iter().cycle().nth(after)
}

/// The values a setting is chosen from, in the menu's order; none for a level
/// or a reading.
fn choices(key: &str) -> Vec<String> {
    let mut names: Vec<&str> = match key {
        "REVERSE" => ReverseView::ALL.map(ReverseView::name).into(),
        "BODY_TYPE" => CarModel::ALL.map(CarModel::name).into(),
        "THEME" => Theme::ALL.map(Theme::name).into(),
        "UI_SIZE" => UiSize::ALL.map(UiSize::name).into(),
        "CODEC" => CODECS.map(codec).into(),
        "FORMAT" => [AspectRatio::Wide, AspectRatio::FourThree]
            .map(AspectRatio::name)
            .into(),
        "AUTO_SWITCH" | "WIRELESS" => [false, true].map(on_off).into(),
        "GNSS_RATE" => return GNSS_RATES.map(|hz| hertz(hz.into())).into(),
        _ => Vec::new(),
    };
    if key == "BODY_TYPE" {
        names.sort_by_key(|name| name.to_lowercase());
    }
    names.into_iter().map(Into::into).collect()
}

/// A setting for the settings page, with the values it takes.
fn setting(key: &str, value: String) -> Setting {
    let level = |min: i32, max: i32, unit: &str| SettingKind::Level {
        min,
        max,
        unit: unit.into(),
    };
    Setting {
        key: key.into(),
        value,
        kind: match key {
            "SPEAKERS" | "MIC" => level(0, 100, "%"),
            "CALLS" => {
                let (min, max) = CALL_VOLUME_DB.into_inner();
                level(min.into(), max.into(), " dB")
            }
            _ => SettingKind::Choice(choices(key)),
        },
    }
}

/// The four row keys understood by the board.
fn phone_index(key: &str) -> Option<usize> {
    PHONE_KEYS[1..].iter().position(|row| *row == key)
}

/// The seconds pairing stays open, in the menu's 3 digits.
fn seconds(left: Option<u64>) -> String {
    left.map_or_else(|| "-".into(), |seconds| seconds.min(999).to_string())
}

fn on_off(on: bool) -> &'static str {
    if on {
        "On"
    } else {
        "Off"
    }
}

fn percent(level: Option<u8>) -> String {
    level.map_or_else(|| "-".into(), |level| format!("{level}%"))
}

/// "0 dB", "+3 dB", "-2 dB".
fn decibels(db: i8) -> String {
    match db {
        0 => "0 dB".into(),
        db => format!("{db:+} dB"),
    }
}

/// "5Hz", in the 4 characters the board's row leaves; "<1Hz" below 1 Hz.
fn hertz(rate: f64) -> String {
    if rate < 0.95 {
        "<1Hz".into()
    } else {
        format!("{rate:.0}Hz")
    }
}

/// "Small" or "Normal", by its DPI.
fn ui_size(dpi: u32) -> String {
    let size = UiSize::with_dpi(dpi).unwrap_or(UiSize::Normal);
    size.name().into()
}

fn codec(codec: CodecChoice) -> &'static str {
    match codec {
        CodecChoice::H264 => "H264",
        CodecChoice::H265 => "H265",
        CodecChoice::Auto => "AUTO",
    }
}

/// Used and total memory: "2.0/7.9 GB", or whole GB from 10 GB ("5/16 GB"),
/// so that with "RAM " it fits the board's 14 characters.
fn gigabytes(used_kib: u64, total_kib: u64) -> String {
    const KIB_PER_GB: f64 = 1024.0 * 1024.0;
    let (used, total) = (used_kib as f64 / KIB_PER_GB, total_kib as f64 / KIB_PER_GB);
    if total < 9.95 {
        format!("{used:.1}/{total:.1} GB")
    } else {
        format!("{used:.0}/{total:.0} GB")
    }
}

fn fix(status: GnssStatus) -> &'static str {
    match status {
        GnssStatus::Fix3d => "3D",
        GnssStatus::Fix2d => "2D",
        GnssStatus::NoFix => "No fix",
        GnssStatus::Stale => "Stale",
        GnssStatus::Waiting => "Waiting",
        GnssStatus::NotDetected => "No receiver",
        GnssStatus::Unavailable => "No GPSD",
        GnssStatus::Connecting => "-",
    }
}

/// The Pi, short: "CM4" for "Raspberry Pi Compute Module 4 Rev 1.1",
/// "Pi 5" for "Raspberry Pi 5 Model B Rev 1.0".
fn model() -> &'static str {
    static MODEL: OnceLock<String> = OnceLock::new();
    MODEL.get_or_init(|| {
        let name = std::fs::read_to_string("/proc/device-tree/model").unwrap_or_default();
        short_model(name.trim_end_matches('\0').trim())
    })
}

fn short_model(name: &str) -> String {
    let name = name.split(" Rev ").next().unwrap_or(name);
    if let Some(module) = name.strip_prefix("Raspberry Pi Compute Module ") {
        return format!("CM{module}");
    }
    if let Some(pi) = name.strip_prefix("Raspberry Pi ") {
        return format!("Pi {}", pi.trim_end_matches(" Model B"));
    }
    match name {
        "" => "-".into(),
        name => name.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_menu_choice_is_a_setting() {
        assert_eq!(
            choice("REVERSE", "PDC"),
            Some(Choice::ReverseView(ReverseView::Pdc))
        );
        assert_eq!(
            choice("FORMAT", "4:3"),
            Some(Choice::AspectRatio(AspectRatio::FourThree))
        );
        assert_eq!(choice("AUTO_SWITCH", "On"), Some(Choice::AutoSwitch(true)));
        assert_eq!(
            choice("BODY_TYPE", "E46"),
            Some(Choice::CarModel(CarModel::E46))
        );
        assert_eq!(choice("GNSS_RATE", "5Hz"), Some(Choice::GnssRate(5)));
        assert_eq!(choice("SPEAKERS", "80%"), Some(Choice::Volume(80)));
        assert_eq!(choice("MIC", "0%"), Some(Choice::Microphone(0)));
        assert_eq!(choice("CALLS", "+3 dB"), Some(Choice::CallVolume(3)));
        assert_eq!(choice("CALLS", "0 dB"), Some(Choice::CallVolume(0)));
        assert_eq!(
            choice("UI_SIZE", "Small"),
            Some(Choice::UiSize(UiSize::Small))
        );
        assert_eq!(
            choice("CODEC", "H265"),
            Some(Choice::VideoCodec(CodecChoice::H265))
        );
        assert_eq!(choice("THEME", "Blue"), Some(Choice::Theme(Theme::Blue)));
        assert_eq!(choice("PAIRING", "On"), Some(Choice::Pairing(true)));
        assert_eq!(choice("PAIRING", "Off"), Some(Choice::Pairing(false)));
        assert_eq!(choice("WIRELESS", "On"), Some(Choice::Wireless(true)));
        assert_eq!(choice("WIRELESS", "Off"), Some(Choice::Wireless(false)));
        // Unknown keys and values change nothing.
        for (key, value) in [
            ("REVERSE", "Mirror"),
            ("GNSS_RATE", "3Hz"),
            ("SPEAKERS", "loud"),
            ("CALLS", "+3"),
            ("FIX", "3D"),
            ("COLOUR", "Red"),
            ("UI_SIZE", "160"),
            ("PAIRING", "120"),
            ("PHONE0", "Disconnect"),
            ("PHONE5", "Disconnect"),
            ("PHONE0", "Forget"),
            ("PHONE5", "Forget"),
            ("WIRELESS", "Forget"),
            ("PHONE1", "Pixel 8"),
            ("PASSWORD", "x7 Kq9!mP2"),
            ("WIRELESS", "Disconnect"),
        ] {
            assert_eq!(choice(key, value), None, "{key} {value}");
        }
    }

    #[test]
    fn board_rows_stay_with_the_same_device_until_the_section_changes() {
        let phone = |id: &str| PairedPhone {
            id: PhoneId(id.into()),
            name: "iPhone".into(),
        };
        let mut board = BoardPhones::default();
        assert_eq!(board.choice("PHONE1", "Forget"), None);
        board.refresh(vec![phone("a"), phone("b"), phone("c"), phone("d")]);
        board.refresh(vec![phone("d"), phone("c"), phone("a"), phone("b")]);
        for (row, device) in [("PHONE1", "a"), ("PHONE4", "d")] {
            assert_eq!(
                board.choice(row, "Disconnect"),
                Some(Choice::Disconnect(phone(device).id))
            );
            assert_eq!(
                board.choice(row, "Forget"),
                Some(Choice::Forget(phone(device).id))
            );
        }
        board.refresh(vec![phone("z"), phone("b"), phone("c"), phone("d")]);
        assert_eq!(board.rows[0].1, None);
        assert_eq!(board.choice("PHONE1", "Forget"), None);
        assert_eq!(board.choice("PHONE1", "Disconnect"), None);
        assert_eq!(
            board.choice("PHONE2", "Forget"),
            Some(Choice::Forget(phone("b").id))
        );
        for (row, value) in [
            ("PHONE0", "Forget"),
            ("PHONE5", "Disconnect"),
            ("PHONE2", "iPhone"),
        ] {
            assert_eq!(board.choice(row, value), None);
        }
        board.rows.clear();
        board.refresh(vec![phone("z")]);
        assert_eq!(
            board.choice("PHONE1", "Forget"),
            Some(Choice::Forget(phone("z").id))
        );
        assert_eq!(board.choice("PHONE4", "Disconnect"), None);
    }

    #[test]
    fn values_are_shown_as_the_menu_spells_them() {
        assert_eq!(decibels(0), "0 dB");
        assert_eq!(decibels(3), "+3 dB");
        assert_eq!(decibels(-2), "-2 dB");
        assert_eq!(percent(Some(80)), "80%");
        assert_eq!(percent(None), "-");
        // As GPSD's cycle gives it, 1 / 0.2005 s.
        assert_eq!(hertz(4.988), "5Hz");
        assert_eq!(hertz(10.0), "10Hz");
        assert_eq!(hertz(0.5), "<1Hz");
        // What the menu sends back for a choice reads as that choice.
        for db in [0, 3, 10, -12, 18] {
            assert_eq!(choice("CALLS", &decibels(db)), Some(Choice::CallVolume(db)));
        }
        for c in CODECS {
            assert_eq!(choice("CODEC", codec(c)), Some(Choice::VideoCodec(c)));
        }
        for view in ReverseView::ALL {
            assert_eq!(
                choice("REVERSE", view.name()),
                Some(Choice::ReverseView(view))
            );
        }
        for model in CarModel::ALL {
            assert_eq!(
                choice("BODY_TYPE", model.name()),
                Some(Choice::CarModel(model))
            );
        }
        // Each fits the menu's 14 characters.
        for status in [
            GnssStatus::Connecting,
            GnssStatus::Unavailable,
            GnssStatus::NotDetected,
            GnssStatus::Waiting,
            GnssStatus::Stale,
            GnssStatus::NoFix,
            GnssStatus::Fix2d,
            GnssStatus::Fix3d,
        ] {
            assert!(fix(status).len() <= 14);
        }
        assert!(format!("{:.5}", -179.123456).len() <= 14);
        assert_eq!(gigabytes(2_097_152, 8_245_824), "2.0/7.9 GB");
        assert_eq!(gigabytes(5_000_000, 16_454_000), "5/16 GB");
        assert_eq!(gigabytes(10_433_000, 10_433_000), "9.9/9.9 GB");
        assert_eq!(gigabytes(10_434_000, 10_434_000), "10/10 GB");
        for total in [0, 1_048_576, 10_433_000, 67_108_864] {
            assert!("RAM ".len() + gigabytes(total, total).len() <= 14);
        }
        // Pairing's seconds, in 3 digits at most.
        assert_eq!(seconds(Some(120)), "120");
        assert_eq!(seconds(Some(1)), "1");
        assert_eq!(seconds(Some(5000)), "999");
        assert_eq!(seconds(None), "-");
    }

    #[test]
    fn next_steps_through_navbridges_choices() {
        let next = |key: &str, current: &str| next(key, current).unwrap();
        assert_eq!(next("REVERSE", "None"), "Camera");
        assert_eq!(next("REVERSE", "PDC"), "None");
        // In alphabetical order.
        let mut body = String::new();
        let order: Vec<String> = (0..CarModel::ALL.len())
            .map(|_| {
                body = next("BODY_TYPE", &body);
                body.clone()
            })
            .collect();
        assert_eq!(
            order,
            [
                "Compact", "Coupe", "E38", "E39", "E46", "E83", "E85", "E86", "Sedan", "SUV",
                "Touring"
            ]
        );
        assert_eq!(next("BODY_TYPE", "Touring"), "Compact");
        assert_eq!(next("GNSS_RATE", "1Hz"), "2Hz");
        assert_eq!(next("GNSS_RATE", "10Hz"), "1Hz");
        // A rate of the receiver's own that the menu does not list.
        assert_eq!(next("GNSS_RATE", "4Hz"), "1Hz");
        assert_eq!(next("UI_SIZE", &ui_size(140)), "Normal");
        assert_eq!(next("UI_SIZE", &ui_size(160)), "Small");
        assert_eq!(next("CODEC", "H264"), "H265");
        assert_eq!(next("CODEC", "H265"), "AUTO");
        assert_eq!(next("CODEC", "AUTO"), "H264");
        assert_eq!(next("THEME", "Amber"), "Blue");
        assert_eq!(next("THEME", "Blue"), "Red");
        assert_eq!(next("THEME", "Red"), "Amber");
        assert_eq!(super::next("FORMAT", "16:9"), None);
        // Each is a choice, and fits the board's 14 characters after its label.
        for (key, label) in [
            ("REVERSE", "Reverse"),
            ("BODY_TYPE", "Body"),
            ("GNSS_RATE", "GNSS rate"),
            ("UI_SIZE", "UI size"),
            ("CODEC", "Codec"),
            ("THEME", "Theme"),
        ] {
            let mut value = String::new();
            for _ in 0..12 {
                value = next(key, &value);
                assert!(choice(key, &value).is_some(), "{key} {value}");
                assert!(label.len() + 1 + value.len() <= 14, "{key} {value}");
            }
        }
    }

    #[test]
    fn the_settings_page_has_every_setting_of_the_menu_and_only_values_it_takes() {
        // The readings, and what the phones' own list does.
        let elsewhere = ["PASSWORD"];
        for (section, keys) in SECTIONS {
            if ["GNSS", "SYSTEM", "PHONES"].contains(&section) {
                continue;
            }
            for key in keys.iter().filter(|key| !elsewhere.contains(key)) {
                assert!(PAGE_KEYS.contains(key), "{key}");
            }
        }
        for key in PAGE_KEYS {
            match setting(key, "-".into()).kind {
                SettingKind::Choice(values) => {
                    assert!(values.len() > 1, "{key}");
                    for value in values {
                        assert!(choice(key, &value).is_some(), "{key} {value}");
                    }
                }
                // As the page sends a level: the number, then the unit.
                SettingKind::Level { min, max, unit } => {
                    for level in [min, max] {
                        let value = format!("{level}{unit}");
                        assert!(choice(key, &value).is_some(), "{key} {value}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_sections_are_the_boards() {
        let keys = |section: &str| {
            SECTIONS
                .iter()
                .find(|(name, _)| *name == section)
                .map(|(_, keys)| keys.to_vec())
        };
        assert_eq!(
            keys("PHONES").unwrap(),
            ["PAIRING", "PHONE1", "PHONE2", "PHONE3", "PHONE4"]
        );
        assert_eq!(keys("WIRELESS").unwrap(), ["WIRELESS", "PASSWORD"]);
        assert_eq!(
            keys("VIDEO").unwrap(),
            ["UI_SIZE", "CODEC", "FORMAT", "THEME"]
        );
        assert_eq!(
            keys("SETTINGS").unwrap(),
            ["REVERSE", "BODY_TYPE", "AUTO_SWITCH", "GNSS_RATE"]
        );
        // Each phone key is a place in the list.
        for (index, key) in keys("PHONES").unwrap()[1..].iter().enumerate() {
            assert_eq!(phone_index(key), Some(index));
        }
        assert_eq!(phone_index("PAIRING"), None);
    }

    #[test]
    fn the_pi_is_named_short() {
        assert_eq!(short_model("Raspberry Pi Compute Module 4 Rev 1.1"), "CM4");
        assert_eq!(short_model("Raspberry Pi Compute Module 5 Rev 1.0"), "CM5");
        assert_eq!(short_model("Raspberry Pi 5 Model B Rev 1.0"), "Pi 5");
        assert_eq!(short_model("Raspberry Pi 4 Model B Rev 1.4"), "Pi 4");
        assert_eq!(short_model(""), "-");
    }
}
