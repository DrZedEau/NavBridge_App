//! Settings' pages and their rows: the rows' labels and values, and what
//! changing one sends the core.

use crate::state::UiState;
use navbridge_common::{
    AspectRatio, CarModel, ClientCommand, ReverseView, Theme, VideoCodec, CALL_VOLUME_DB,
};

/// The projection DPIs Settings offers.
pub(crate) const DPI_CHOICES: [u32; 2] = [160, 140];

/// Settings' pages, which its list names, each with its own rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettingsPage {
    /// The UI's theme and shape.
    Application,
    /// Wireless Android Auto and its phones.
    Wireless,
    /// The audio codec's levels and the calls'.
    Audio,
    /// What the phone is asked for: its DPI and video codec.
    Video,
    /// What NavBridge does with the car's I-Bus.
    Ibus,
}

/// Settings' list, top to bottom.
pub(crate) const SETTINGS_PAGES: [SettingsPage; 5] = [
    SettingsPage::Application,
    SettingsPage::Wireless,
    SettingsPage::Audio,
    SettingsPage::Video,
    SettingsPage::Ibus,
];

impl SettingsPage {
    /// Its name, in the list and as its title.
    pub(crate) fn title(self) -> &'static str {
        match self {
            SettingsPage::Application => "Application",
            SettingsPage::Wireless => "Wireless",
            SettingsPage::Audio => "Audio",
            SettingsPage::Video => "Video",
            SettingsPage::Ibus => "IBUS Integration",
        }
    }

    /// Its rows' places in `SETTINGS`, which lists each page's rows together.
    pub(crate) fn places(self) -> std::ops::Range<usize> {
        let first = SETTINGS.iter().position(|&row| page(row) == self);
        let count = SETTINGS.iter().filter(|&&row| page(row) == self).count();
        first.map_or(0..0, |first| first..first + count)
    }
}

/// Settings' rows, on their pages, top to bottom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Setting {
    /// Wireless Android Auto: the hotspot, and Bluetooth for phones.
    Hotspot,
    /// The hotspot's password, hidden until shown, for a computer to join it.
    Password,
    /// The one paired phone called for wireless Android Auto, or any.
    DefaultPhone,
    /// Ends the wireless session; then, Connect phone calls phones again.
    Disconnect,
    /// The UI's colours.
    Theme,
    /// The UI's shape: 400x240, or 320x240 for a 4:3 panel.
    AspectRatio,
    /// Whether the core asks the board for NavBridge's picture when it starts.
    AutoSwitch,
    /// What the screen shows in reverse: nothing, the camera or the PDC.
    Reverse,
    /// The car the PDC's page draws: one of the listed models, or Default.
    CarModel,
    /// Gives the car's clock the Pi's time, through the board.
    CarClock,
    Dpi,
    /// The video codec the phone is asked for.
    Codec,
    Volume,
    /// How much louder than the speakers' volume calls play.
    CallVolume,
    Microphone,
}

/// Every row, page by page in the list's order.
pub(crate) const SETTINGS: [Setting; 15] = [
    Setting::Theme,
    Setting::AspectRatio,
    Setting::Hotspot,
    Setting::Password,
    Setting::DefaultPhone,
    Setting::Disconnect,
    Setting::Volume,
    Setting::CallVolume,
    Setting::Microphone,
    Setting::Dpi,
    Setting::Codec,
    Setting::AutoSwitch,
    Setting::Reverse,
    Setting::CarModel,
    Setting::CarClock,
];

/// How long Set car clock reads "Sent" after a press.
const CAR_CLOCK_SENT: std::time::Duration = std::time::Duration::from_secs(3);

pub(crate) fn settings_index(state: &UiState) -> usize {
    state.settings_index.min(SETTINGS.len() - 1)
}

pub(crate) fn selected_setting(state: &UiState) -> Setting {
    SETTINGS[settings_index(state)]
}

/// The chosen line of Settings' list.
pub(crate) fn settings_choice(state: &UiState) -> usize {
    state.settings_choice.min(SETTINGS_PAGES.len() - 1)
}

/// Opens a page of Settings' list, on its first row.
pub(crate) fn open_settings_page(state: &mut UiState, page: SettingsPage) {
    state.settings_choice = SETTINGS_PAGES.iter().position(|&p| p == page).unwrap_or(0);
    state.settings_page = Some(page);
    state.settings_index = page.places().start;
    state.settings_editing = false;
}

/// A row's place in `SETTINGS`, as taps name it.
#[cfg(test)]
pub(crate) fn place(row: Setting) -> usize {
    SETTINGS.iter().position(|&setting| setting == row).unwrap()
}

/// Changes the open row's value, up or down: the hotspot, the DPI and the
/// video codec switch, the password shows or hides, the audio codec's levels
/// move by 1%, the call volume by
/// 1 dB, the theme, the default phone, Reverse and Car step to the next or
/// previous one, the aspect ratio and the automatic switch switch, Disconnect
/// ends the wireless session, or once ended calls phones again, and Set car
/// clock gives the car the Pi's time.
pub(crate) fn change_setting(
    state: &mut UiState,
    up: bool,
    commands: &std::sync::mpsc::Sender<ClientCommand>,
) {
    if !state.core_connected {
        return;
    }
    let setting = selected_setting(state);
    let snapshot = &mut state.snapshot;
    let audio = &mut snapshot.system.audio;
    // Each change shows at once; the core's next snapshot confirms it.
    match setting {
        Setting::Hotspot => {
            let enabled = !snapshot.wireless.enabled;
            let _ = commands.send(ClientCommand::SetWireless { enabled });
            snapshot.wireless.enabled = enabled;
        }
        // Hidden at once; shown once the core's snapshot brings the password,
        // which it sends as soon as it is asked.
        Setting::Password => {
            let show = !snapshot.wireless.show_password;
            let _ = commands.send(ClientCommand::ShowWifiPassword { show });
            if !show {
                snapshot.wireless.show_password = false;
                snapshot.wireless.password = None;
            }
        }
        // Any phone, then each paired one.
        Setting::DefaultPhone => {
            let bluetooth = &mut snapshot.bluetooth;
            let choices: Vec<Option<String>> = std::iter::once(None)
                .chain(bluetooth.phones.iter().map(|p| Some(p.address.clone())))
                .collect();
            let address = cycle(&choices, &bluetooth.default_phone, up);
            let _ = commands.send(ClientCommand::SetDefaultPhone {
                address: address.clone(),
            });
            bluetooth.default_phone = address;
        }
        Setting::Disconnect => {
            if snapshot.bluetooth.paused {
                let _ = commands.send(ClientCommand::ConnectPhone);
                snapshot.bluetooth.paused = false;
            } else if snapshot.projection.wireless {
                let _ = commands.send(ClientCommand::DisconnectPhone);
                snapshot.bluetooth.paused = true;
            }
        }
        Setting::Dpi => {
            let dpi = match snapshot.projection.dpi {
                dpi if dpi == DPI_CHOICES[0] => DPI_CHOICES[1],
                _ => DPI_CHOICES[0],
            };
            let _ = commands.send(ClientCommand::SetDpi { dpi });
            snapshot.projection.dpi = dpi;
        }
        Setting::Codec => {
            let codec = match snapshot.projection.codec {
                VideoCodec::H264 => VideoCodec::H265,
                VideoCodec::H265 => VideoCodec::H264,
            };
            let _ = commands.send(ClientCommand::SetVideoCodec { codec });
            snapshot.projection.codec = codec;
        }
        // At either end, a held key sends nothing more.
        Setting::Volume => {
            if let Some(percent) = moved(audio.volume_percent, up) {
                let _ = commands.send(ClientCommand::SetVolume { percent });
                audio.volume_percent = Some(percent);
            }
        }
        Setting::Microphone => {
            if let Some(percent) = moved(audio.microphone_percent, up) {
                let _ = commands.send(ClientCommand::SetMicrophone { percent });
                audio.microphone_percent = Some(percent);
            }
        }
        Setting::CallVolume => {
            if let Some(db) = louder(audio.call_volume_db, up) {
                let _ = commands.send(ClientCommand::SetCallVolume { db });
                audio.call_volume_db = Some(db);
            }
        }
        Setting::Theme => {
            let theme = cycle(&Theme::ALL, &snapshot.theme, up);
            let _ = commands.send(ClientCommand::SetTheme { theme });
            snapshot.theme = theme;
        }
        // The next render lays the page out in the other shape; a phone in a
        // session starts it again, to get the margins.
        Setting::AspectRatio => {
            let aspect_ratio = match state.aspect_ratio() {
                AspectRatio::Wide => AspectRatio::FourThree,
                AspectRatio::FourThree => AspectRatio::Wide,
            };
            state.set_aspect_ratio(aspect_ratio);
            let (width, height) = state.frame_size;
            let _ = commands.send(ClientCommand::SetFrameSize { width, height });
            let _ = commands.send(ClientCommand::SetAspectRatio { aspect_ratio });
        }
        // For the core's next start: the picture shown now stays.
        Setting::AutoSwitch => {
            let enabled = !snapshot.auto_switch;
            let _ = commands.send(ClientCommand::SetAutoSwitch { enabled });
            snapshot.auto_switch = enabled;
        }
        Setting::Reverse => {
            let view = cycle(&ReverseView::ALL, &snapshot.reverse_view, up);
            let _ = commands.send(ClientCommand::SetReverseView { view });
            snapshot.reverse_view = view;
        }
        Setting::CarModel => {
            let model = cycle(&CarModel::ALL, &snapshot.car_model, up);
            let _ = commands.send(ClientCommand::SetCarModel { model });
            snapshot.car_model = model;
        }
        // Only with the board connected and the Pi's clock synchronized, as
        // the core checks too.
        Setting::CarClock => {
            if car_clock_ready(snapshot) {
                let _ = commands.send(ClientCommand::SetCarClock);
                state.car_clock_sent = Some(std::time::Instant::now());
            }
        }
    }
}

/// The choice after `current`, or the one before; past either end, round
/// again. A current choice that is not among them counts as the first.
pub(crate) fn cycle<T: Clone + PartialEq>(choices: &[T], current: &T, up: bool) -> T {
    let n = choices.len();
    let i = choices.iter().position(|c| c == current).unwrap_or(0);
    choices[if up { i + 1 } else { i + n - 1 } % n].clone()
}

/// Set car clock can act: the board is connected and the Pi's clock
/// synchronized.
fn car_clock_ready(snapshot: &navbridge_common::AppSnapshot) -> bool {
    snapshot.vehicle.interface && snapshot.clock_synced
}

/// What Set car clock shows: the time it gives the car, "Sent" just after a
/// press, or why it cannot.
fn car_clock_value(state: &UiState) -> String {
    let snapshot = &state.snapshot;
    if !snapshot.vehicle.interface {
        "n/a".into()
    } else if !snapshot.clock_synced {
        "Not synced".into()
    } else if state
        .car_clock_sent
        .is_some_and(|at| at.elapsed() < CAR_CLOCK_SENT)
    {
        "Sent".into()
    } else {
        crate::render::clock_text()
    }
}

/// A level's next 1% step, unless it has none that way or the codec is missing.
pub(crate) fn moved(level: Option<u8>, up: bool) -> Option<u8> {
    let level = level?;
    Some(step(level, up)).filter(|&next| next != level)
}

/// The next 1% step from a level.
pub(crate) fn step(percent: u8, up: bool) -> u8 {
    if up {
        percent.saturating_add(1).min(100)
    } else {
        percent.saturating_sub(1)
    }
}

/// The call volume's next 1 dB step, unless it has none that way or calls do
/// not play in the car.
pub(crate) fn louder(db: Option<i8>, up: bool) -> Option<i8> {
    let db = db?;
    let next = if up {
        db.saturating_add(1)
    } else {
        db.saturating_sub(1)
    };
    CALL_VOLUME_DB.contains(&next).then_some(next)
}

/// The page a row is on.
pub(crate) fn page(row: Setting) -> SettingsPage {
    match row {
        Setting::Theme | Setting::AspectRatio => SettingsPage::Application,
        Setting::Hotspot | Setting::Password | Setting::DefaultPhone | Setting::Disconnect => {
            SettingsPage::Wireless
        }
        Setting::Volume | Setting::CallVolume | Setting::Microphone => SettingsPage::Audio,
        Setting::Dpi | Setting::Codec => SettingsPage::Video,
        Setting::AutoSwitch | Setting::Reverse | Setting::CarModel | Setting::CarClock => {
            SettingsPage::Ibus
        }
    }
}

/// Whether a row shows a switch, and whether it is on.
pub(crate) fn setting_switch(state: &UiState, row: Setting) -> Option<bool> {
    match row {
        Setting::Hotspot => Some(state.snapshot.wireless.enabled),
        Setting::AutoSwitch => Some(state.snapshot.auto_switch),
        _ => None,
    }
}

/// The default phone's name, while it is paired; none for any phone.
pub(crate) fn default_phone(state: &UiState) -> Option<&str> {
    let bluetooth = &state.snapshot.bluetooth;
    let address = bluetooth.default_phone.as_deref()?;
    bluetooth
        .phones
        .iter()
        .find(|phone| phone.address == address)
        .map(|phone| phone.name.as_str())
}

/// A row's label and value; a switch, as the hotspot's, shows its value
/// instead.
pub(crate) fn setting_text(state: &UiState, row: Setting) -> (&'static str, String) {
    let snapshot = &state.snapshot;
    let percent = |level: Option<u8>| level.map_or_else(|| "n/a".into(), |p| format!("{p}%"));
    let number = |value: u32| match value {
        0 => "n/a".into(),
        value => value.to_string(),
    };
    match row {
        Setting::Hotspot => ("Hotspot", String::new()),
        // Shown, it is n/a until the hotspot has started since the core did.
        Setting::Password => (
            "Password",
            match &snapshot.wireless {
                wireless if !wireless.show_password => "Hidden".into(),
                wireless => wireless.password.clone().unwrap_or_else(|| "n/a".into()),
            },
        ),
        Setting::DefaultPhone => (
            "Default phone",
            default_phone(state).unwrap_or("Any").into(),
        ),
        // A wireless session's phone, to disconnect; once disconnected, the
        // phones that Connect calls.
        Setting::Disconnect if snapshot.bluetooth.paused => {
            ("Connect", default_phone(state).unwrap_or("Any").into())
        }
        Setting::Disconnect => (
            "Disconnect",
            if !snapshot.projection.wireless {
                "n/a".into()
            } else if snapshot.projection.phone_name.is_empty() {
                "Phone".into()
            } else {
                snapshot.projection.phone_name.clone()
            },
        ),
        Setting::Dpi => ("DPI", number(snapshot.projection.dpi)),
        Setting::Codec => ("Codec", snapshot.projection.codec.name().into()),
        Setting::Volume => ("Speakers", percent(snapshot.system.audio.volume_percent)),
        Setting::CallVolume => (
            "Calls",
            snapshot
                .system
                .audio
                .call_volume_db
                .map_or_else(|| "n/a".into(), decibels),
        ),
        Setting::Microphone => (
            "Microphone",
            percent(snapshot.system.audio.microphone_percent),
        ),
        Setting::Theme => ("Theme", snapshot.theme.name().into()),
        Setting::AspectRatio => ("Aspect ratio", state.aspect_ratio().name().into()),
        Setting::AutoSwitch => ("Automatic switch", String::new()),
        Setting::CarModel => ("Car", snapshot.car_model.name().into()),
        Setting::Reverse => ("Reverse", snapshot.reverse_view.name().into()),
        Setting::CarClock => ("Set car clock", car_clock_value(state)),
    }
}

/// A gain as Settings shows it: "+6 dB", "0 dB", "-3 dB".
pub(crate) fn decibels(db: i8) -> String {
    match db {
        0 => "0 dB".into(),
        db => format!("{db:+} dB"),
    }
}
