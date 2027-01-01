pub mod ipc_client;
pub mod ipc_output;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Physical/logical dimensions of the NavBridge shell UI.
pub const UI_WIDTH: u32 = 400;
pub const UI_HEIGHT: u32 = 240;
/// The UI's width on a 4:3 panel, which settings.toml can choose: the same
/// height.
pub const UI_WIDTH_4_3: u32 = 320;

/// Dimensions advertised to Android Auto and used by the media pipeline.
pub const MEDIA_WIDTH: u32 = 800;
pub const MEDIA_HEIGHT: u32 = 480;
pub const MEDIA_DPI: u32 = 160;

/// The projection frame, which the core decodes and the UI shows: a file
/// beside the IPC socket, in a tmpfs directory open only to NavBridge:
/// /run/navbridge for the services, a private one for the run scripts.
pub fn video_frame_path(socket_path: impl AsRef<Path>) -> PathBuf {
    socket_path.as_ref().with_file_name("video.rgba")
}

/// The reverse camera's frame, beside the projection's and in the same format.
pub fn camera_frame_path(socket_path: impl AsRef<Path>) -> PathBuf {
    socket_path.as_ref().with_file_name("camera.rgba")
}

/// The Pi's clock is synchronized, by chrony or systemd-timesyncd, from GNSS
/// or the network, as `timedatectl` reports it. Until it is, its time may be
/// wrong: the menu shows none, and the core gives the car's clock none.
pub fn clock_synced() -> bool {
    // SAFETY: with no mode bits, adjtimex only reads the kernel's clock state
    // into the timex it is given.
    unsafe {
        let mut timex: libc::timex = std::mem::zeroed();
        libc::adjtimex(&mut timex) >= 0 && timex.status & libc::STA_UNSYNC == 0
    }
}

/// The Pi's local time now, in its time zone.
pub fn local_time() -> libc::tm {
    // SAFETY: localtime_r fills the tm it is given, from the current time.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut local: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut local);
        local
    }
}

pub const VIDEO_FRAME_MAGIC: [u8; 4] = *b"NBRG";
pub const VIDEO_FRAME_HEADER_SIZE: usize = 20;

pub const DEFAULT_SOCKET_PATH: &str = "/run/navbridge/core.sock";

/// How much louder than the speakers' volume calls play, in dB: phones send a
/// call's audio well below music's loudness.
pub const CALL_VOLUME_DB: std::ops::RangeInclusive<i8> = -12..=18;

/// The Pi's own readings; each is absent while it cannot be read.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SystemSnapshot {
    /// How busy the CPUs were over the last second, in percent of them all.
    #[serde(default)]
    pub cpu_percent: Option<f64>,
    #[serde(default)]
    pub memory: Option<MemoryUsage>,
    /// The SoC's temperature, in °C.
    #[serde(default)]
    pub cpu_temp_c: Option<f32>,
    #[serde(default)]
    pub audio: AudioSnapshot,
}

/// The memory in use, which the kernel cannot make available, and all of it,
/// in KiB.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct MemoryUsage {
    pub used_kib: u64,
    pub total_kib: u64,
}

/// The USB codec that ALSA plays to and records from.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AudioSnapshot {
    /// The codec's name and USB IDs; absent while ALSA has no such card.
    #[serde(default)]
    pub codec: Option<String>,
    /// The codec's output and input as its hardware runs them; absent while
    /// nothing plays or records.
    #[serde(default)]
    pub output: Option<StreamFormat>,
    #[serde(default)]
    pub input: Option<StreamFormat>,
    /// Output volume and microphone gain from the ALSA mixer.
    pub volume: String,
    /// The same levels in percent, for the CD changer menu; absent without
    /// the codec.
    #[serde(default)]
    pub volume_percent: Option<u8>,
    #[serde(default)]
    pub microphone_percent: Option<u8>,
    /// The call volume, in dB over the speakers' volume; absent while calls
    /// do not play in the car.
    #[serde(default)]
    pub call_volume_db: Option<i8>,
}

/// A running stream's channels and sampling rate.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct StreamFormat {
    pub channels: u32,
    pub rate: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProjectionPhase {
    #[default]
    WaitingForPhone,
    Starting,
    Running,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectionSnapshot {
    pub phase: ProjectionPhase,
    pub status: String,
    pub phone_connected: bool,
    pub streaming: bool,
    #[serde(default)]
    pub phone_name: String,
    /// The session runs over the hotspot: wireless Android Auto.
    #[serde(default)]
    pub wireless: bool,
    /// The DPI the phone is asked for when it connects, as settings.toml or
    /// the CD changer menu chose it.
    #[serde(default)]
    pub dpi: u32,
    /// The codec the phone is asked for when it connects, as settings.toml or
    /// the CD changer menu chose it: one of them, or Auto.
    #[serde(default)]
    pub codec: CodecChoice,
    /// The video decoder in use, such as "FFmpeg 7.1.5 h264 (software)".
    #[serde(default)]
    pub decoder: String,
}

impl Default for ProjectionSnapshot {
    fn default() -> Self {
        Self {
            phase: ProjectionPhase::WaitingForPhone,
            status: "Connect an Android phone by USB".into(),
            phone_connected: false,
            streaming: false,
            phone_name: String::new(),
            wireless: false,
            dpi: 0,
            codec: CodecChoice::default(),
            decoder: String::new(),
        }
    }
}

/// How large the phone draws its interface, as settings.toml's ui_size or the
/// CD changer menu chooses it, for Android Auto and CarPlay. The video stays
/// 800x480.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiSize {
    Small,
    Normal,
}

impl UiSize {
    /// The CD changer menu's order.
    pub const ALL: [UiSize; 2] = [UiSize::Small, UiSize::Normal];

    pub fn name(self) -> &'static str {
        match self {
            UiSize::Small => "Small",
            UiSize::Normal => "Normal",
        }
    }

    /// The DPI Android Auto is asked for: an eighth less than Normal for Small.
    /// CarPlay gets a screen size in millimetres from it.
    pub fn dpi(self) -> u32 {
        match self {
            UiSize::Small => 140,
            UiSize::Normal => MEDIA_DPI,
        }
    }

    /// The size with this DPI, if one has it.
    pub fn with_dpi(dpi: u32) -> Option<Self> {
        Self::ALL.into_iter().find(|size| size.dpi() == dpi)
    }
}

/// The projection video codec. Android Auto and CarPlay both support
/// H.264 and can negotiate H.265 when available.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoCodec {
    #[default]
    H264,
    H265,
}

impl VideoCodec {
    /// "H.264" or "H.265".
    pub fn name(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::H265 => "H.265",
        }
    }
}

/// The codec chosen in settings.toml or the CD changer menu: one of them, or
/// Auto, which asks for the one the board decodes in hardware.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodecChoice {
    H264,
    H265,
    #[default]
    Auto,
}

impl CodecChoice {
    /// The codec the phone is asked for. For Auto, `hardware` gives the
    /// codec this board decodes in hardware, if any, H.264 first; without
    /// one, H.264, which every phone encodes and FFmpeg decodes faster in
    /// software. A phone without H.265 stays on H.264 either way.
    pub fn codec(self, hardware: impl FnOnce() -> Option<VideoCodec>) -> VideoCodec {
        match self {
            Self::H264 => VideoCodec::H264,
            Self::H265 => VideoCodec::H265,
            Self::Auto => hardware().unwrap_or(VideoCodec::H264),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProjectionEvent {
    PhoneConnected,
    PhoneDisconnected,
    StreamingReady,
    RequestHostUi,
}

/// The GNSS receiver, as GPSD reports it. A reading is absent until the
/// receiver gives it, and again once it is too old to trust.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct GnssSnapshot {
    /// The receiver GPSD reads, by its driver and port: "u-blox (ttyACM1)".
    pub receiver: Option<String>,
    pub status: GnssStatus,
    pub satellites: Option<Satellites>,
    pub position: Option<Position>,
    /// Above mean sea level, in metres; 3D fixes only.
    pub altitude_m: Option<f64>,
    /// Over the ground, in km/h.
    pub speed_kmh: Option<f64>,
    /// The horizontal dilution of precision.
    pub hdop: Option<f64>,
    /// The fix's time, in UTC, as GPSD gives it: "2026-09-20T12:00:00.000Z".
    pub utc: Option<String>,
    /// The fixes the receiver gives per second, from GPSD's cycle time.
    pub rate_hz: Option<f64>,
}

/// What GPSD and its receiver do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GnssStatus {
    /// Until GPSD answers.
    #[default]
    Connecting,
    /// GPSD does not answer.
    Unavailable,
    /// GPSD reports no receiver.
    NotDetected,
    /// A receiver, which has given no position report yet.
    Waiting,
    /// The receiver's last position report is too old.
    Stale,
    NoFix,
    Fix2d,
    Fix3d,
}

/// The satellites the receiver uses for its fix, and those it sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Satellites {
    pub used: u32,
    pub visible: u32,
}

/// In degrees.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Position {
    pub latitude: f64,
    pub longitude: f64,
}

/// The car, as its I-Bus reports it through the carrier board's
/// microcontroller, which decodes the bus and says what changed. A reading is
/// absent until the microcontroller knows it, and while it does not.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct VehicleSnapshot {
    /// What the I-Bus link does, or why it does not.
    pub status: String,
    /// The microcontroller is connected and speaks NavBridge's protocol,
    /// whether or not the car is talking.
    #[serde(default)]
    pub interface: bool,
    /// The version of the firmware on a NavBridge CM4's microcontroller, while
    /// it is connected: navbridge-helper can update that one.
    #[serde(default)]
    pub firmware: Option<String>,
    /// The microcontroller's events since the core started, and lines from it
    /// that could not be read.
    #[serde(default)]
    pub events: u64,
    pub bad_lines: u64,
    pub ignition: Option<Ignition>,
    /// The instrument cluster's road speed, in steps of 2 km/h.
    pub speed_kmh: Option<u16>,
    /// Engine speed, in steps of 100 rpm.
    pub rpm: Option<u16>,
    pub coolant_c: Option<i8>,
    pub outside_c: Option<i8>,
    /// The range left, in km, from the cluster's on-board computer.
    #[serde(default)]
    pub range_km: Option<u16>,
    /// Average consumption ("Consumption 1"), in tenths of a litre per
    /// 100 km, from the cluster's on-board computer.
    #[serde(default)]
    pub consumption_dl: Option<u16>,
    /// The handbrake is pulled, as the cluster last reported it.
    #[serde(default)]
    pub handbrake: Option<bool>,
    /// The headlights' low beam is on, as the light module last reported it.
    #[serde(default)]
    pub low_beam: Option<bool>,
    /// The gearbox, manual or automatic, is in reverse, as the cluster last
    /// reported it.
    #[serde(default)]
    pub reverse: Option<bool>,
    /// The park distance control's distances, while the board asks for them,
    /// in reverse with the PDC's view.
    #[serde(default)]
    pub pdc: Option<PdcDistances>,
    /// The picture the display shows, as the board switched it.
    #[serde(default)]
    pub picture: Option<Picture>,
    /// The board's CD changer emulator, which the radio needs to play its CD
    /// changer input, unless the car has a real CD changer.
    #[serde(default)]
    pub changer: Option<Changer>,
}

/// What the board's CD changer emulator does.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Changer {
    /// The ignition is off, or the firmware was built without the emulator.
    Off,
    /// The ignition is on: a real CD changer still has time to answer.
    Waiting,
    /// It answers the radio as its CD changer: the car has none.
    Emulated,
    /// The car has a real CD changer, so the emulator stays off.
    Real,
}

/// The picture the car's display shows, which the carrier board switches.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Picture {
    /// NavBridge's: the car's buttons are for it.
    Pi,
    /// The factory navigation's: the buttons are for it and the radio.
    Navigation,
}

/// The ignition key's position, as the instrument cluster reports it.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Ignition {
    Off,
    /// Position 1: radio and accessories.
    Accessory,
    /// Position 2: ignition on.
    On,
    Starting,
}

/// What the UI shows: the phone's projection, or in reverse the camera or the
/// PDC, as settings.toml chooses.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AppSnapshot {
    pub projection: ProjectionSnapshot,
    #[serde(default)]
    pub vehicle: VehicleSnapshot,
    /// The PDC's colours.
    #[serde(default)]
    pub theme: Theme,
    /// What the screen shows while the car is in reverse.
    #[serde(default)]
    pub reverse_view: ReverseView,
    /// The reverse camera, while the reverse view is the camera.
    #[serde(default)]
    pub camera: Option<CameraState>,
    /// The model the PDC's page draws.
    #[serde(default)]
    pub car_model: CarModel,
    /// For the UI's own menu, in a car with a real CD changer, and the
    /// settings page.
    #[serde(default)]
    pub phones: PhonesSnapshot,
    /// The settings page, while a phone can open it.
    #[serde(default)]
    pub web_page: Option<WebPage>,
    /// While phones' sessions are held off for maintenance: what the car's
    /// screen says of it.
    #[serde(default)]
    pub updating: Option<String>,
}

/// The settings page that navbridge-helper serves to a phone that shares its
/// connection over Bluetooth: what the car's screen shows to open it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebPage {
    /// As the phone's browser takes it: "http://192.168.44.2".
    pub address: String,
    /// A browser has the page: the screen has no more to show.
    pub opened: bool,
}

/// A setting as the settings page shows it. Its key and values are the CD
/// changer menu's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Setting {
    pub key: String,
    /// Its value now; "-" while there is none.
    pub value: String,
    pub kind: SettingKind,
}

/// The values a setting takes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingKind {
    /// One of these.
    Choice(Vec<String>),
    /// A whole number from `min` to `max`, followed by its unit: "80%".
    Level { min: i32, max: i32, unit: String },
}

/// The BlueZ device path. The UI returns this opaque identifier unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedPhone {
    pub id: PhoneId,
    pub name: String,
}

/// The paired phones and wireless mode, as the CD changer menu shows them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhonesSnapshot {
    /// Up to four phones, each with a stable identity across refreshes.
    pub paired: Vec<PairedPhone>,
    /// The seconds pairing stays open, while it is.
    pub pairing_left: Option<u64>,
    pub wireless: bool,
    /// The hotspot's password, once wireless mode has been on.
    pub password: Option<String>,
    /// The one phone called for wireless mode, if settings.toml has one.
    #[serde(default)]
    pub preferred: Option<PhoneId>,
}

/// A choice in the UI's own menu or on the settings page: the CD changer
/// menu's, on its NavBridge page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MenuChoice {
    /// Opens Bluetooth pairing, or closes it before its time.
    Pairing(bool),
    Wireless(bool),
    Disconnect(PhoneId),
    Forget(PhoneId),
    /// The one phone to call for wireless mode, or every paired phone.
    Prefer(Option<PhoneId>),
}

/// What the reverse camera does.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraState {
    /// No camera at the configured path.
    #[default]
    Missing,
    /// Open with its format agreed, waiting for reverse.
    Ready { name: String, format: String },
    /// Streaming to the frame file.
    Showing { name: String, format: String },
    /// There, but it cannot be used: what went wrong.
    Failed(String),
}

/// The car, as settings.toml's car_model names it, whose drawing the PDC's
/// page shows: a BMW by its chassis code, or a body type for any car.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CarModel {
    /// Z4 Roadster.
    E85,
    /// Z4 Coupé.
    E86,
    /// 3 Series.
    E46,
    /// 7 Series.
    E38,
    /// 5 Series.
    E39,
    /// X3.
    E83,
    /// A five-door hatchback.
    Compact,
    /// A five-door SUV with roof rails.
    Suv,
    /// A two-door fastback.
    Coupe,
    /// A four-door saloon with a boot. Also settings.toml's "default", a
    /// choice there was before.
    #[default]
    #[serde(alias = "default")]
    Sedan,
    /// A five-door estate with roof rails.
    Touring,
}

impl CarModel {
    /// The PDC page's drawings, numbered in this order; the CD changer menu
    /// lists them alphabetically.
    pub const ALL: [CarModel; 11] = [
        CarModel::E85,
        CarModel::E86,
        CarModel::E46,
        CarModel::E38,
        CarModel::E39,
        CarModel::E83,
        CarModel::Compact,
        CarModel::Suv,
        CarModel::Coupe,
        CarModel::Sedan,
        CarModel::Touring,
    ];

    pub fn name(self) -> &'static str {
        match self {
            CarModel::E85 => "E85",
            CarModel::E86 => "E86",
            CarModel::E46 => "E46",
            CarModel::E38 => "E38",
            CarModel::E39 => "E39",
            CarModel::E83 => "E83",
            CarModel::Compact => "Compact",
            CarModel::Suv => "SUV",
            CarModel::Coupe => "Coupe",
            CarModel::Sedan => "Sedan",
            CarModel::Touring => "Touring",
        }
    }
}

/// What the screen shows while the car is in reverse, as settings.toml's
/// reverse_view chooses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReverseView {
    /// Nothing: the screen stays as it is.
    #[default]
    None,
    /// The reverse camera, through a USB video grabber.
    Camera,
    /// The park distance control: the car, its sensors and their distances.
    Pdc,
}

impl ReverseView {
    /// The CD changer menu's order.
    pub const ALL: [ReverseView; 3] = [ReverseView::None, ReverseView::Camera, ReverseView::Pdc];

    pub fn name(self) -> &'static str {
        match self {
            ReverseView::None => "None",
            ReverseView::Camera => "Camera",
            ReverseView::Pdc => "PDC",
        }
    }
}

/// The park distance control's sensors as its module last gave them, left to
/// right as seen from above the car, in its own units (centimetres, as far as
/// is known); 255 where a sensor sees nothing.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct PdcDistances {
    pub front: [u8; 4],
    pub rear: [u8; 4],
}

/// The UI's colours: amber, blue or red on black.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    Amber,
    Blue,
    /// In place of the green that versions up to v0.5.1 had: a settings.toml
    /// with that one still loads.
    #[serde(alias = "green")]
    Red,
}

impl Theme {
    /// As settings.toml lists them.
    pub const ALL: [Theme; 3] = [Theme::Amber, Theme::Blue, Theme::Red];

    pub fn name(self) -> &'static str {
        match self {
            Theme::Amber => "Amber",
            Theme::Blue => "Blue",
            Theme::Red => "Red",
        }
    }

    /// The one settings.toml has, for what draws before the core says it: the
    /// default if the file cannot be read.
    pub fn saved(settings: &Path) -> Self {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Saved {
            theme: Theme,
        }
        std::fs::read_to_string(settings)
            .ok()
            .and_then(|raw| toml::from_str::<Saved>(&raw).ok())
            .unwrap_or_default()
            .theme
    }
}

/// The UI's shape, as settings.toml's aspect_ratio chooses it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AspectRatio {
    /// The 400x240 layout, which NavBridge calls 16:9, though it is 5:3 like
    /// Android Auto's 800x480.
    #[default]
    #[serde(rename = "16:9")]
    Wide,
    /// The 320x240 layout.
    #[serde(rename = "4:3")]
    FourThree,
}

impl AspectRatio {
    /// As the CD changer menu shows it: "16:9" or "4:3".
    pub fn name(self) -> &'static str {
        match self {
            Self::Wide => "16:9",
            Self::FourThree => "4:3",
        }
    }

    /// The UI's layout width in this shape, at its UI_HEIGHT.
    pub fn ui_width(self) -> u32 {
        match self {
            Self::Wide => UI_WIDTH,
            Self::FourThree => UI_WIDTH_4_3,
        }
    }
}

/// A finger or the mouse on the projection: x and y are in Android Auto's
/// 800x480 pixels, whatever size the UI shows it at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TouchKind {
    Down,
    Move,
    Up,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NavigationKey {
    Up,
    Down,
    Left,
    Right,
    Select,
    Back,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhoneAction {
    NextTrack,
    PreviousTrack,
    VoiceAssistant,
    AnswerCall,
    /// Hangs up, or rejects an incoming call.
    EndCall,
    PhoneHome,
    /// The phone's navigation app, such as Google Maps or Waze.
    OpenMaps,
    /// The phone's media screen.
    OpenMedia,
    /// Pauses or resumes, as the phone knows whether music is playing.
    PlayPause,
    // Android Auto's further keys, sent as they are; the README says what a
    // Pixel did with each.
    PhoneMusic,
    PhoneAppSwitch,
    PhoneTel,
    /// Any key, by its Android or Android Auto code, sent as it is.
    Key(u32),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientCommand {
    Hello { client: String },
    SetFrameSize { width: u32, height: u32 },
    RequestSnapshot,
    SetNightMode { enabled: bool },
    SetParkingBrake { engaged: bool },
    ResumeProjection,
    NavigationInput { key: NavigationKey, pressed: bool },
    Touch { kind: TouchKind, x: u32, y: u32 },
    PhoneAction { action: PhoneAction },
    Choose { choice: MenuChoice },
    ListPhones,
    // Asks for `ServerEvent::Settings`.
    ListSettings,
    // Sets one of those settings, and asks for them all again.
    Set { key: String, value: String },
    // The settings page to show on the car's screen, or none. The core drops
    // it after WEB_PAGE_TIME unless it comes again.
    ShowWebPage { page: Option<WebPage> },
    // Ends every phone's session and starts none, for maintenance, with what
    // the car's screen says meanwhile; none ends that. Also for WEB_PAGE_TIME.
    HoldPhones { notice: Option<String> },
    // Has the board's microcontroller start its bootloader, which takes new
    // firmware over USB.
    StartBootloader,
}

/// How long the core keeps what navbridge-helper last sent of the settings
/// page and of an update, should the helper stop without a word.
pub const WEB_PAGE_TIME: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    Hello {
        version: String,
        ui_width: u32,
        ui_height: u32,
        media_width: u32,
        media_height: u32,
        media_dpi: u32,
        /// The UI's shape as settings.toml or the CD changer menu chose it.
        aspect_ratio: AspectRatio,
    },
    /// The UI's shape, as the CD changer menu just chose it: the UI lays
    /// itself out in it at once and says its new size, which starts the
    /// phone's session again with the margins that shape needs.
    AspectRatio {
        aspect_ratio: AspectRatio,
    },
    /// Boxed: a snapshot is far larger than the other events.
    Snapshot {
        snapshot: Box<AppSnapshot>,
    },
    ProjectionEvent {
        event: ProjectionEvent,
    },
    /// The settings, for the settings page, after ListSettings or Set.
    Settings {
        settings: Vec<Setting>,
    },
    /// A car button, from the I-Bus, for the UI to act on as on a key: its
    /// press, then its release.
    Input {
        action: InputAction,
        pressed: bool,
    },
}

/// What a car button does, named as keyboard.toml names the UI's actions;
/// PhoneKey is "phone_key_" and its code, such as "phone_key_2".
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
// The derived names, which the impls below call for all but PhoneKey.
#[serde(remote = "Self", rename_all = "snake_case")]
pub enum InputAction {
    Up,
    Down,
    Left,
    Right,
    Select,
    Back,
    Home,
    NormalMode,
    NightMode,
    ParkingBrakeOn,
    ParkingBrakeOff,
    NextTrack,
    PreviousTrack,
    VoiceAssistant,
    AnswerCall,
    EndCall,
    PhoneHome,
    OpenMaps,
    OpenMedia,
    PlayPause,
    PhoneMusic,
    PhoneAppSwitch,
    PhoneTel,
    /// Any key, by its Android or Android Auto code, sent to the phone as it
    /// is: for trying the keys that have no name here.
    #[serde(skip)]
    PhoneKey(u32),
}

const PHONE_KEY: &str = "phone_key_";

impl Serialize for InputAction {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::PhoneKey(code) => serializer.serialize_str(&format!("{PHONE_KEY}{code}")),
            _ => InputAction::serialize(self, serializer),
        }
    }
}

impl<'de> Deserialize<'de> for InputAction {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // A visitor, so that an error points at the name in core.toml.
        struct Name;
        impl serde::de::Visitor<'_> for Name {
            type Value = InputAction;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a command's name")
            }

            fn visit_str<E: serde::de::Error>(self, name: &str) -> Result<InputAction, E> {
                use serde::de::{IntoDeserializer, Unexpected};
                let Some(code) = name.strip_prefix(PHONE_KEY) else {
                    return InputAction::deserialize(name.into_deserializer());
                };
                // Digits alone: the number's own parser takes a leading +.
                let digits = code.bytes().all(|b| b.is_ascii_digit());
                match code.parse() {
                    Ok(code) if digits => Ok(InputAction::PhoneKey(code)),
                    _ => Err(E::invalid_value(
                        Unexpected::Str(name),
                        &"phone_key_ and a key code, such as phone_key_2",
                    )),
                }
            }
        }
        deserializer.deserialize_str(Name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_commands_round_trip_device_ids_and_reject_old_row_numbers() {
        let id = PhoneId("/org/bluez/hci0/dev_00_11_22_33_44_55".into());
        for choice in [MenuChoice::Disconnect(id.clone()), MenuChoice::Forget(id)] {
            let json = serde_json::to_string(&ClientCommand::Choose {
                choice: choice.clone(),
            })
            .unwrap();
            assert!(matches!(serde_json::from_str::<ClientCommand>(&json),
                Ok(ClientCommand::Choose { choice: received }) if received == choice));
        }
        for action in ["disconnect", "forget"] {
            let old = serde_json::json!({"type": "choose", "choice": { (action): 0 }});
            assert!(serde_json::from_value::<ClientCommand>(old).is_err());
        }
    }

    #[test]
    fn the_video_frame_sits_beside_the_socket() {
        assert_eq!(
            video_frame_path(DEFAULT_SOCKET_PATH),
            Path::new("/run/navbridge/video.rgba")
        );
        assert_eq!(
            video_frame_path("/run/user/1000/navbridge-run.x/core.sock"),
            Path::new("/run/user/1000/navbridge-run.x/video.rgba")
        );
    }

    #[test]
    fn the_camera_frame_sits_beside_the_projection_frame() {
        assert_eq!(
            camera_frame_path(DEFAULT_SOCKET_PATH),
            Path::new("/run/navbridge/camera.rgba")
        );
        assert_eq!(
            camera_frame_path(DEFAULT_SOCKET_PATH).parent(),
            video_frame_path(DEFAULT_SOCKET_PATH).parent()
        );
    }

    #[test]
    fn display_and_media_geometry_are_intentionally_different() {
        assert_eq!((UI_WIDTH, UI_HEIGHT), (400, 240));
        assert_eq!((MEDIA_WIDTH, MEDIA_HEIGHT, MEDIA_DPI), (800, 480, 160));
        assert_eq!(MEDIA_WIDTH, UI_WIDTH * 2);
        assert_eq!(MEDIA_HEIGHT, UI_HEIGHT * 2);
        assert_eq!(UI_WIDTH_4_3 * 3, UI_HEIGHT * 4);
    }

    #[test]
    fn aspect_ratios_are_saved_as_settings_names_them() {
        for (aspect_ratio, json, width) in [
            (AspectRatio::Wide, "\"16:9\"", UI_WIDTH),
            (AspectRatio::FourThree, "\"4:3\"", UI_WIDTH_4_3),
        ] {
            assert_eq!(serde_json::to_string(&aspect_ratio).unwrap(), json);
            assert_eq!(
                serde_json::from_str::<AspectRatio>(json).unwrap(),
                aspect_ratio
            );
            assert_eq!(format!("\"{}\"", aspect_ratio.name()), json);
            assert_eq!(aspect_ratio.ui_width(), width);
        }
    }

    #[test]
    fn a_car_buttons_command_is_named_or_a_key_code() {
        let read = |name: &str| serde_json::from_str::<InputAction>(&format!("\"{name}\""));
        assert_eq!(read("phone_music").unwrap(), InputAction::PhoneMusic);
        assert!(read("phone_menu").is_err());
        assert_eq!(read("phone_key_2").unwrap(), InputAction::PhoneKey(2));
        assert_eq!(
            read("phone_key_65544").unwrap(),
            InputAction::PhoneKey(65544)
        );
        for name in [
            "phone_key_",
            "phone_key_x",
            "phone_key_+2",
            "phone_key_-1",
            "phone_key_4294967296",
            "phone_soft_right",
            "phone_key",
        ] {
            assert!(read(name).is_err(), "{name}");
        }
        // As the core sends it to the UI.
        for action in [InputAction::PhoneTel, InputAction::PhoneKey(65541)] {
            let json = serde_json::to_string(&action).unwrap();
            assert_eq!(serde_json::from_str::<InputAction>(&json).unwrap(), action);
        }
        assert_eq!(
            serde_json::to_string(&InputAction::PhoneKey(2)).unwrap(),
            "\"phone_key_2\""
        );
        assert_eq!(
            serde_json::to_string(&InputAction::PhoneTel).unwrap(),
            "\"phone_tel\""
        );
    }

    #[test]
    fn settings_lists_each_theme_and_reverse_view_once() {
        assert_eq!(Theme::ALL.map(Theme::name), ["Amber", "Blue", "Red"]);
        assert_eq!(
            ReverseView::ALL.map(ReverseView::name),
            ["None", "Camera", "PDC"]
        );
        assert_eq!(Theme::ALL[0], Theme::default());
        assert_eq!(ReverseView::ALL[0], ReverseView::default());
    }

    #[test]
    fn the_saved_theme_is_read_without_the_core() {
        let path = std::env::temp_dir().join(format!("navbridge-theme-{}", std::process::id()));
        assert_eq!(Theme::saved(&path), Theme::Amber, "no file");
        for (file, theme) in [
            ("wireless = true\ntheme = \"blue\"\n", Theme::Blue),
            ("theme = \"red\"\n", Theme::Red),
            ("theme = \"green\"\n", Theme::Red),
            ("wireless = true\n", Theme::Amber),
            ("theme = \"pink\"\n", Theme::Amber),
            ("theme = \n", Theme::Amber),
        ] {
            std::fs::write(&path, file).unwrap();
            assert_eq!(Theme::saved(&path), theme, "{file}");
        }
        std::fs::remove_file(path).unwrap();
        // The file NavBridge comes with.
        let bundled = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/settings.toml");
        assert_eq!(Theme::saved(&bundled), Theme::Amber);
    }

    #[test]
    fn codecs_read_as_core_toml_names_them() {
        let codec = |name: &str| serde_json::from_str::<VideoCodec>(&format!("\"{name}\""));
        assert_eq!(codec("h264").unwrap(), VideoCodec::H264);
        assert_eq!(codec("h265").unwrap(), VideoCodec::H265);
        assert!(codec("hevc").is_err());
        let choice = |name: &str| serde_json::from_str::<CodecChoice>(&format!("\"{name}\""));
        assert_eq!(choice("h264").unwrap(), CodecChoice::H264);
        assert_eq!(choice("h265").unwrap(), CodecChoice::H265);
        assert_eq!(choice("auto").unwrap(), CodecChoice::Auto);
        assert!(choice("AUTO").is_err());
        // Without a choice, Auto.
        assert_eq!(CodecChoice::default(), CodecChoice::Auto);
        assert_eq!(ProjectionSnapshot::default().codec, CodecChoice::Auto);
    }

    #[test]
    fn auto_asks_for_the_codec_the_board_decodes_in_hardware() {
        let unasked = || -> Option<VideoCodec> { panic!("only Auto looks at the hardware") };
        assert_eq!(CodecChoice::H264.codec(unasked), VideoCodec::H264);
        assert_eq!(CodecChoice::H265.codec(unasked), VideoCodec::H265);
        // A Pi 5: H.265 in hardware. A Pi 4: H.264. Neither: H.264 in software.
        for hardware in [Some(VideoCodec::H265), Some(VideoCodec::H264)] {
            assert_eq!(CodecChoice::Auto.codec(|| hardware), hardware.unwrap());
        }
        assert_eq!(CodecChoice::Auto.codec(|| None), VideoCodec::H264);
    }
}
