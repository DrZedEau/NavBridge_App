use crate::services::camera::CameraConfig;
use crate::services::carplay::CarPlayConfig;
use crate::services::ibus::Button;
use navbridge_common::{CodecChoice, InputAction, VideoCodec, DEFAULT_SOCKET_PATH, MEDIA_DPI};
use serde::{de::IgnoredAny, Deserialize};
use std::{collections::BTreeMap, fs, net::SocketAddr, path::Path};
use tracing::warn;
// Unknown keys are rejected so that a typo stops the core instead of being ignored.
#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CoreConfig {
    pub socket_path: String,
    pub snapshot_interval_ms: u64,
    /// `[projection]` as core.toml has it, each key there or not.
    #[serde(rename = "projection")]
    projection_keys: ProjectionKeys,
    /// Not read as such: `[projection]`'s keys, else those a core.toml from
    /// before it has in `[android_auto]`, else the built-in ones.
    #[serde(skip)]
    pub projection: ProjectionConfig,
    pub android_auto: AndroidAutoConfig,
    pub audio: AudioConfig,
    pub ibus: IbusConfig,
    pub wireless: WirelessConfig,
    pub carplay: CarPlayConfig,
    pub camera: CameraConfig,
}
impl Default for CoreConfig {
    fn default() -> Self {
        Self {
            socket_path: DEFAULT_SOCKET_PATH.into(),
            snapshot_interval_ms: 500,
            projection_keys: Default::default(),
            projection: Default::default(),
            android_auto: Default::default(),
            audio: Default::default(),
            ibus: Default::default(),
            wireless: Default::default(),
            carplay: Default::default(),
            camera: Default::default(),
        }
    }
}
impl CoreConfig {
    pub fn load(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        Self::parse(&fs::read_to_string(path)?)
    }

    /// core.toml's text, checked, with what one section takes from another.
    fn parse(text: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let mut s: Self = toml::from_str(text)?;
        // The installer keeps a board's own core.toml, which may be older.
        let older = s.android_auto.older_projection();
        if older != ProjectionKeys::default() {
            warn!(
                "core.toml has decoder or left_hand_drive in [android_auto]: \
                 they now go in [projection], whose own keys win"
            );
        }
        let dpi = s.projection_keys.dpi.or(s.android_auto.dpi);
        if let Some(dpi) = dpi.filter(|dpi| *dpi != MEDIA_DPI) {
            warn!(
                dpi,
                "core.toml's dpi is no longer read: Video > UI size in the menu, or \
                 settings.toml's ui_size, sets how large the phone draws its interface"
            );
        }
        let codec = s.projection_keys.codec.or(s.android_auto.codec);
        if let Some(codec) = codec.filter(|codec| *codec != CodecChoice::Auto) {
            warn!(
                ?codec,
                "core.toml's codec is no longer read: Video > Codec in the menu, or \
                 settings.toml's video_codec, sets the one the phone is asked for"
            );
        }
        s.projection = s.projection_keys.or(older);
        s.android_auto.projection = s.projection;
        s.android_auto.phone_keys = s.ibus.phone_keys();
        if s.android_auto.certificate.is_some() != s.android_auto.private_key.is_some() {
            return Err("certificate and private_key must be supplied together".into());
        }
        s.wireless.check()?;
        s.carplay.check()?;
        Ok(s)
    }
}
/// The Wi-Fi that becomes wireless Android Auto's hotspot.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct WirelessConfig {
    /// The Wi-Fi interface, as `ip link` names it.
    pub interface: String,
    /// The hotspot's channel, in the 5 GHz band.
    pub channel: u32,
}
impl Default for WirelessConfig {
    fn default() -> Self {
        Self {
            interface: "wlan0".into(),
            // Usable in the EU without radar detection.
            channel: 36,
        }
    }
}
impl WirelessConfig {
    /// The 5 GHz band's 20 MHz channels.
    const CHANNELS: [u32; 25] = [
        36, 40, 44, 48, 52, 56, 60, 64, 100, 104, 108, 112, 116, 120, 124, 128, 132, 136, 140, 144,
        149, 153, 157, 161, 165,
    ];

    /// An interface name as Linux allows one, and a 5 GHz channel.
    pub fn check(&self) -> Result<(), String> {
        let name = &self.interface;
        let named = (1..=15).contains(&name.len())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
            && name != "."
            && name != "..";
        if !named {
            return Err(format!(
                "wireless.interface is not an interface name: {name:?}"
            ));
        }
        if !Self::CHANNELS.contains(&self.channel) {
            return Err(format!(
                "wireless.channel must be a 5 GHz channel (36, 40, 44, 48, ... 165), not {}",
                self.channel
            ));
        }
        Ok(())
    }
}
/// `[projection]`: the phone's picture, which Android Auto sends, and CarPlay
/// will.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProjectionConfig {
    /// Not from core.toml: how large the phone draws its screen, as Android
    /// Auto's DPI, which the UI size sets for each session.
    pub dpi: u32,
    /// Not from core.toml: the codec the phone is asked for, or Auto: the one
    /// the board decodes in hardware, else H.264. settings.toml has it.
    pub codec: CodecChoice,
    /// Which decoder shows the picture.
    pub decoder: DecoderChoice,
    /// Whether the driver sits on the left.
    pub left_hand_drive: bool,
}
impl Default for ProjectionConfig {
    fn default() -> Self {
        Self {
            dpi: MEDIA_DPI,
            codec: CodecChoice::Auto,
            decoder: DecoderChoice::Auto,
            left_hand_drive: true,
        }
    }
}
/// The keys a core.toml sets in `[projection]`, or, from before it, in
/// `[android_auto]`.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
struct ProjectionKeys {
    /// No longer read: settings.toml's ui_size and video_codec replace them. A
    /// core.toml from before still loads.
    dpi: Option<u32>,
    codec: Option<CodecChoice>,
    decoder: Option<DecoderChoice>,
    left_hand_drive: Option<bool>,
}
impl ProjectionKeys {
    /// Each key set here, else in `older`, else the built-in one.
    fn or(self, older: Self) -> ProjectionConfig {
        let built_in = ProjectionConfig::default();
        ProjectionConfig {
            dpi: built_in.dpi,
            codec: built_in.codec,
            decoder: self.decoder.or(older.decoder).unwrap_or(built_in.decoder),
            left_hand_drive: self
                .left_hand_drive
                .or(older.left_hand_drive)
                .unwrap_or(built_in.left_hand_drive),
        }
    }
}
#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AndroidAutoConfig {
    /// No longer read: the phone is always asked for 60 frames a second. A
    /// core.toml from before still loads.
    #[serde(rename = "fps")]
    _fps: IgnoredAny,
    /// No longer read, as `[projection]`'s.
    dpi: Option<u32>,
    codec: Option<CodecChoice>,
    /// `[projection]`'s keys, where a core.toml from before it has them,
    /// which `[projection]`'s own replace.
    decoder: Option<DecoderChoice>,
    left_hand_drive: Option<bool>,
    /// Not from [android_auto]: [projection], which the session reads.
    #[serde(skip)]
    pub projection: ProjectionConfig,
    pub certificate: Option<String>,
    pub private_key: Option<String>,
    /// Development: the phone's head unit server (Android Auto developer
    /// settings) as IP:port, used while no phone is plugged in by USB.
    pub head_unit_server: Option<SocketAddr>,
    /// Not from core.toml: the columns the phone leaves black for the UI's
    /// shape, set for each session from the size the UI asks for.
    #[serde(skip)]
    pub margin_width: u32,
    /// Not from core.toml: the codec the phone is asked for, as each session
    /// settles the projection's codec choice.
    #[serde(skip)]
    pub video_codec: VideoCodec,
    /// Not from [android_auto]: the key codes [ibus.buttons] sends as they
    /// are, by phone_key_<code>, which the car also tells the phone it has.
    #[serde(skip)]
    pub phone_keys: Vec<u32>,
}
impl Default for AndroidAutoConfig {
    fn default() -> Self {
        Self {
            _fps: IgnoredAny,
            dpi: None,
            codec: None,
            decoder: None,
            left_hand_drive: None,
            projection: ProjectionConfig::default(),
            certificate: None,
            private_key: None,
            head_unit_server: None,
            margin_width: 0,
            video_codec: VideoCodec::H264,
            phone_keys: Vec::new(),
        }
    }
}
impl AndroidAutoConfig {
    /// The `[projection]` keys a core.toml from before it has here.
    fn older_projection(&self) -> ProjectionKeys {
        ProjectionKeys {
            dpi: None,
            codec: None,
            decoder: self.decoder,
            left_hand_drive: self.left_hand_drive,
        }
    }
}
/// Which decoder shows the projection.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DecoderChoice {
    /// The board's hardware decoder (Pi 4 / CM4), else FFmpeg's software one.
    #[default]
    Auto,
    Software,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AudioConfig {
    pub enabled: bool,
    pub playback_device: String,
    pub capture_device: String,
}
impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            playback_device: "plug:SLAVE=\"dmix:CARD=CODEC,DEV=0\"".into(),
            capture_device: "plug:SLAVE=\"dsnoop:CARD=CODEC,DEV=0\"".into(),
        }
    }
}
#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct IbusConfig {
    pub enabled: bool,
    /// The carrier board's microcontroller's USB serial port, on which it
    /// tells what happens on the I-Bus.
    pub device: String,
    /// What each of the car's buttons does; a button left out does nothing.
    pub buttons: BTreeMap<Button, InputAction>,
    /// The Pi shuts down when the ignition goes off, or once it has been off
    /// for `shutdown_delay_s` seconds, unless it comes back first.
    pub shutdown: bool,
    pub shutdown_delay_s: u64,
    /// The car's clock gets the Pi's local time once a start, as soon as the
    /// Pi's clock is synchronized and the board can set it.
    pub set_car_clock: bool,
    /// Not from core.toml: settings.toml's auto_switch, which asks the board
    /// for NavBridge's picture the first time its port opens.
    #[serde(skip)]
    pub auto_switch: bool,
}
impl Default for IbusConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            device: "/dev/serial/by-id/usb-NavBridge_NavBridge_CM4_MCU-if00".into(),
            buttons: default_buttons(),
            shutdown: true,
            shutdown_delay_s: 0,
            set_car_clock: true,
            auto_switch: false,
        }
    }
}
impl IbusConfig {
    /// The key codes the buttons send as they are, each once.
    pub fn phone_keys(&self) -> Vec<u32> {
        let mut codes = Vec::new();
        for action in self.buttons.values() {
            if let InputAction::PhoneKey(code) = *action {
                if !codes.contains(&code) {
                    codes.push(code);
                }
            }
        }
        codes
    }
}
/// What each button does unless core.toml says otherwise.
fn default_buttons() -> BTreeMap<Button, InputAction> {
    BTreeMap::from([
        (Button::Preset1, InputAction::VoiceAssistant),
        (Button::Preset2, InputAction::Back),
        (Button::Preset3, InputAction::OpenMaps),
        (Button::Preset4, InputAction::OpenMedia),
        (Button::Preset5, InputAction::Up),
        (Button::Preset6, InputAction::Down),
        (Button::Next, InputAction::NextTrack),
        (Button::Previous, InputAction::PreviousTrack),
        (Button::Menu, InputAction::PhoneHome),
        (Button::TapeDirection, InputAction::PlayPause),
        (Button::KnobPress, InputAction::Select),
        (Button::KnobLeft, InputAction::Left),
        (Button::KnobRight, InputAction::Right),
        (Button::WheelNext, InputAction::NextTrack),
        (Button::WheelPrevious, InputAction::PreviousTrack),
        (Button::WheelSendEnd, InputAction::VoiceAssistant),
        (Button::WheelRt, InputAction::AnswerCall),
    ])
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shipped_config_parses_and_unknown_keys_are_rejected() {
        let c = CoreConfig::parse(include_str!("../../../config/core.toml")).unwrap();
        // The shipped picture is the built-in one, which Android Auto gets.
        assert_eq!(
            (c.projection.dpi, c.projection.codec, c.projection.decoder),
            (160, CodecChoice::Auto, DecoderChoice::Auto)
        );
        assert!(c.projection.left_hand_drive);
        assert_eq!(c.projection, ProjectionConfig::default());
        assert_eq!(c.android_auto.projection, c.projection);
        assert!(c.ibus.enabled);
        assert_eq!(c.ibus.device, IbusConfig::default().device);
        // The shipped table is the built-in one, where CLOCK does nothing.
        assert_eq!(c.ibus.buttons, default_buttons());
        assert!(!c.ibus.buttons.contains_key(&Button::Clock));
        // No key codes: the car offers the phone its own keys alone.
        assert!(c.ibus.phone_keys().is_empty());
        assert!(c.ibus.shutdown);
        assert_eq!(c.ibus.shutdown_delay_s, 0);
        // CarPlay is on as shipped. The coprocessor is the board's, with a CM4
        // or a CM5, at the address it has; without one, it is looked for at
        // both.
        assert!(c.carplay.enabled);
        assert_eq!(c.carplay.mfi_bus, CarPlayConfig::default().mfi_bus);
        assert_eq!(c.carplay.mfi_addresses(), [0x10]);
        // No camera named: the first USB grabber, while Reverse is Camera.
        assert_eq!(c.camera, CameraConfig::default());
        assert_eq!(c.camera.device, None);
        let c: CoreConfig =
            toml::from_str("[camera]\ndevice = \"/dev/v4l/by-id/usb-grabber-video-index0\"")
                .unwrap();
        assert_eq!(
            c.camera.device.as_deref(),
            Some(Path::new("/dev/v4l/by-id/usb-grabber-video-index0"))
        );
        // The shipped Wi-Fi is the Pi's own, on the channel used so far.
        assert_eq!(c.wireless, WirelessConfig::default());
        assert_eq!(
            (c.wireless.interface.as_str(), c.wireless.channel),
            ("wlan0", 36)
        );
        assert_eq!(c.wireless.check(), Ok(()));
        let c: CoreConfig = toml::from_str("[ibus.buttons]\npreset_1 = \"home\"").unwrap();
        assert_eq!(
            c.ibus.buttons,
            BTreeMap::from([(Button::Preset1, InputAction::Home)])
        );
        // The phone's further keys can go on any button.
        for (name, action) in [
            ("phone_music", InputAction::PhoneMusic),
            ("phone_app_switch", InputAction::PhoneAppSwitch),
            ("phone_tel", InputAction::PhoneTel),
        ] {
            let c: CoreConfig =
                toml::from_str(&format!("[ibus.buttons]\nclock = \"{name}\"")).unwrap();
            assert_eq!(
                c.ibus.buttons,
                BTreeMap::from([(Button::Clock, action)]),
                "{name}"
            );
        }
        // Any key by its code, which the car then also offers the phone.
        assert!(c.ibus.phone_keys().is_empty());
        let c: CoreConfig = toml::from_str(
            "[ibus.buttons]\nmenu = \"phone_key_2\"\nclock = \"phone_key_65544\"\n\
             preset_1 = \"phone_key_2\"\npreset_2 = \"back\"",
        )
        .unwrap();
        assert_eq!(
            c.ibus.buttons.get(&Button::Menu),
            Some(&InputAction::PhoneKey(2))
        );
        assert_eq!(c.ibus.phone_keys(), [2, 65544]);
        // A wrong one, or one taken out as the phone ignored it, is shown where
        // core.toml has it.
        for wrong in ["phone_key_x", "phone_soft_right", "phone_calendar"] {
            let error =
                toml::from_str::<CoreConfig>(&format!("[ibus.buttons]\nmenu = \"{wrong}\""))
                    .unwrap_err()
                    .to_string();
            assert!(error.contains("line 2"), "{error}");
        }
        let c = CoreConfig::parse("[projection]\ndecoder = \"software\"").unwrap();
        assert_eq!(c.projection.decoder, DecoderChoice::Software);
        let c = CoreConfig::parse("[projection]\nleft_hand_drive = false").unwrap();
        assert!(!c.projection.left_hand_drive);
        assert_eq!(c.android_auto.projection, c.projection);
        // A value it cannot take, in [projection] or where it was before.
        for wrong in ["decoder = \"gpu\"", "left_hand_drive = 1"] {
            for section in ["projection", "android_auto"] {
                let text = format!("[{section}]\n{wrong}");
                assert!(toml::from_str::<CoreConfig>(&text).is_err(), "{text}");
            }
        }
        // The frame rate, from before it was always 60, is still accepted.
        assert!(toml::from_str::<CoreConfig>("[android_auto]\nfps = 30").is_ok());
        let c: CoreConfig =
            toml::from_str("[android_auto]\nhead_unit_server = \"127.0.0.1:5277\"").unwrap();
        assert_eq!(
            c.android_auto.head_unit_server,
            Some(SocketAddr::from(([127, 0, 0, 1], 5277)))
        );
        for typo in [
            "[carplay]\ndpi = 240",
            "[android_auto]\nfsp = 60",
            "[projection]\ndpl = 160",
            // Android Auto's own keys stay in [android_auto].
            "[projection]\nfps = 60",
            "[projection]\nhead_unit_server = \"127.0.0.1:5277\"",
            "[ibus]\nport = \"/dev/ttyACM0\"",
            "[ibus.buttons]\npreset_7 = \"home\"",
            "[ibus.buttons]\npreset_1 = \"jump\"",
            "[ibus.buttons]\npreset_1 = \"phone_key_\"",
            "[ibus.buttons]\npreset_1 = \"phone_key_-1\"",
            // The buttons that switch the picture have no name to bind.
            "[ibus.buttons]\ntelephone = \"home\"",
            "[ibus.buttons]\nam = \"home\"",
            "[ibus.buttons]\nfm = \"home\"",
            "[ibus.buttons]\nmode = \"home\"",
            "[ibus.buttons]\nradio_menu = \"home\"",
            "[ibus.buttons]\ntone = \"home\"",
            "[ibus.buttons]\nselect = \"home\"",
            "[ibus.buttons]\ninfo = \"home\"",
            "snapshot_ms = 500",
            // An address, not a host name: resolving one could stall startup.
            "[android_auto]\nhead_unit_server = \"phone:5277\"",
            "[wireless]\nchanel = 44",
            // settings.toml's reverse_view switches the camera, not core.toml.
            "[camera]\nenabled = true",
        ] {
            assert!(toml::from_str::<CoreConfig>(typo).is_err(), "{typo}");
        }
    }
    #[test]
    fn an_older_core_toml_keeps_the_picture_it_set_in_android_auto() {
        // As a board's own core.toml has it, which the installer keeps.
        let c = CoreConfig::parse(
            "[android_auto]\ndpi = 140\ncodec = \"h265\"\ndecoder = \"software\"\n\
             left_hand_drive = false",
        )
        .unwrap();
        let older = ProjectionConfig {
            dpi: MEDIA_DPI,
            codec: CodecChoice::Auto,
            decoder: DecoderChoice::Software,
            left_hand_drive: false,
        };
        assert_eq!(c.projection, older);
        assert_eq!(c.android_auto.projection, older);
        // Where both have a key, [projection]'s wins; the others still come
        // from before.
        let c = CoreConfig::parse(
            "[projection]\ndecoder = \"auto\"\n\
             [android_auto]\ndecoder = \"software\"\nleft_hand_drive = false",
        )
        .unwrap();
        assert_eq!(
            c.projection,
            ProjectionConfig {
                dpi: MEDIA_DPI,
                codec: CodecChoice::Auto,
                decoder: DecoderChoice::Auto,
                left_hand_drive: false,
            }
        );
        // The DPI and codec, which settings.toml alone now has, change nothing.
        for text in [
            "[projection]\ndpi = 160",
            "[projection]\ndpi = 140",
            "[projection]\ndpi = 0",
            "[android_auto]\ndpi = 1001",
            "[projection]\ncodec = \"auto\"",
            "[projection]\ncodec = \"h265\"",
            "[android_auto]\ncodec = \"h264\"",
        ] {
            let c = CoreConfig::parse(text).unwrap();
            assert_eq!(c.projection, ProjectionConfig::default(), "{text}");
        }
    }
    #[test]
    fn carplay_takes_another_bus_or_address_for_the_coprocessor() {
        let c: CoreConfig =
            toml::from_str("[carplay]\nmfi_bus = \"/dev/i2c-1\"\nmfi_address = 0x11").unwrap();
        assert_eq!(c.carplay.mfi_bus, Path::new("/dev/i2c-1"));
        assert_eq!(c.carplay.mfi_addresses(), [0x11]);
        // One of them alone keeps the other.
        let c: CoreConfig = toml::from_str("[carplay]\nmfi_address = 0x12").unwrap();
        assert_eq!(c.carplay.mfi_bus, CarPlayConfig::default().mfi_bus);
        for typo in [
            "[carplay]\nmfi_adress = 0x10",
            "[carplay]\nmfi_address = \"0x10\"",
            "[carplay]\nmfi_address = -1",
        ] {
            assert!(toml::from_str::<CoreConfig>(typo).is_err(), "{typo}");
        }
        // An address I2C cannot have stops the core at start.
        let path = std::env::temp_dir().join(format!(
            "navbridge-core-carplay-test-{}.toml",
            std::process::id()
        ));
        fs::write(&path, "[carplay]\nmfi_address = 0x80").unwrap();
        let loaded = CoreConfig::load(&path);
        fs::remove_file(&path).unwrap();
        assert!(loaded.unwrap_err().to_string().contains("mfi_address"));
    }
    #[test]
    fn a_loaded_config_offers_its_buttons_key_codes_to_the_phone() {
        let path = std::env::temp_dir().join(format!(
            "navbridge-core-config-test-{}.toml",
            std::process::id()
        ));
        fs::write(
            &path,
            "[ibus.buttons]\nmenu = \"phone_key_2\"\nclock = \"home\"",
        )
        .unwrap();
        let loaded = CoreConfig::load(&path);
        fs::remove_file(&path).unwrap();
        assert_eq!(loaded.unwrap().android_auto.phone_keys, [2]);
    }
    #[test]
    fn the_hotspot_takes_another_interface_or_5_ghz_channel() {
        let c: CoreConfig =
            toml::from_str("[wireless]\ninterface = \"wlx00c0caa5b7d1\"\nchannel = 149").unwrap();
        assert_eq!(
            (c.wireless.interface.as_str(), c.wireless.channel),
            ("wlx00c0caa5b7d1", 149)
        );
        assert_eq!(c.wireless.check(), Ok(()));
        // One of them alone keeps the other.
        let c: CoreConfig = toml::from_str("[wireless]\nchannel = 44").unwrap();
        assert_eq!(c.wireless.interface, "wlan0");
        let wireless = |interface: &str, channel| WirelessConfig {
            interface: interface.into(),
            channel,
        };
        // A 2.4 GHz channel, and one the 5 GHz band does not have.
        assert!(wireless("wlan0", 6).check().is_err());
        assert!(wireless("wlan0", 37).check().is_err());
        // Not names of an interface: the name goes into a path under /sys.
        for name in [
            "",
            "..",
            "wlan0/../eth0",
            "wlan 0",
            "an-interface-name-too-long",
        ] {
            assert!(wireless(name, 36).check().is_err(), "{name:?}");
        }
    }
}
