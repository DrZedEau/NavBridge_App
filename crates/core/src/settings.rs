//! File-backed projection, audio, wireless and vehicle preferences.
use navbridge_common::{AspectRatio, CarModel, CodecChoice, ReverseView, Theme, UiSize};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};
use tracing::warn;

pub const PATH: &str = "/var/lib/navbridge/settings.toml";

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Saved {
    pub wireless_android_auto: bool,
    /// How large the phone draws its interface, instead of core.toml's dpi.
    pub ui_size: Option<UiSize>,
    /// What ui_size replaced, an exact DPI: still read, until a size is
    /// chosen.
    pub dpi: Option<u32>,
    /// The projection's codec, instead of core.toml's.
    pub video_codec: Option<CodecChoice>,
    /// The codec's output volume and microphone gain, in percent of their range.
    pub volume: Option<u8>,
    pub microphone: Option<u8>,
    /// How much louder than the codec's volume calls play, in dB.
    pub call_volume_db: i8,
    /// The UI's colours.
    pub theme: Theme,
    /// Whether the core asks the carrier board for NavBridge's picture when
    /// it starts; off, the board's own choice, the navigation's, stays.
    pub auto_switch: bool,
    /// What the screen shows in reverse: nothing, the camera or the PDC.
    pub reverse_view: ReverseView,
    /// The car the PDC's page draws.
    pub car_model: CarModel,
    /// The UI's shape, instead of frontend.toml's width.
    pub aspect_ratio: Option<AspectRatio>,
    /// The fixes per second the GNSS receiver is set to; without one, its own.
    pub gnss_rate_hz: Option<u32>,
    /// The one phone called for wireless Android Auto, by its Bluetooth
    /// address; without one, every paired phone is called.
    pub default_phone: Option<String>,
}

impl Saved {
    /// Keep Android Auto discovery and the UI greeting on the same valid DPI.
    pub fn effective_dpi(&self, configured: u32) -> u32 {
        self.ui_size
            .map(UiSize::dpi)
            .or(self.dpi.filter(|dpi| (1..=1000).contains(dpi)))
            .unwrap_or(configured)
    }
}

pub struct Settings {
    path: PathBuf,
    /// What is saved, read from the file once; one change at a time, so that
    /// none is lost.
    saved: Mutex<Saved>,
}

impl Settings {
    /// Older installations may have no state file until the first change.
    /// An explicitly selected file must exist.
    pub fn load(configured: Option<&Path>) -> io::Result<Self> {
        let path = configured.unwrap_or_else(|| Path::new(PATH));
        let saved = match fs::read_to_string(path) {
            Ok(raw) => toml::from_str(&raw).map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{}: {error}", path.display()),
                )
            })?,
            Err(error) if configured.is_none() && error.kind() == io::ErrorKind::NotFound => {
                Saved::default()
            }
            Err(error) => {
                return Err(io::Error::new(
                    error.kind(),
                    format!("{}: {error}", path.display()),
                ))
            }
        };
        Ok(Self {
            path: path.into(),
            saved: Mutex::new(saved),
        })
    }

    #[cfg(test)]
    pub(crate) fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        if path.exists() {
            return Self::load(Some(&path)).unwrap();
        }
        Self {
            path,
            saved: Mutex::new(Saved::default()),
        }
    }

    /// What is saved; without a readable file, the defaults.
    pub fn saved(&self) -> Saved {
        self.saved.lock().unwrap().clone()
    }

    /// Changes what is saved, writing the whole file again; a change to what
    /// it already was writes nothing.
    pub fn update(&self, change: impl FnOnce(&mut Saved)) {
        let mut saved = self.saved.lock().unwrap();
        let before = saved.clone();
        change(&mut saved);
        if *saved == before {
            return;
        }
        if let Err(e) = write(&self.path, &saved) {
            warn!(%e, path = %self.path.display(), "could not keep the settings");
        }
    }
}

/// How long a level stays unchanged before it is kept.
pub const SETTLE: Duration = Duration::from_millis(500);

/// A choice that a held key changes many times a second, such as a volume:
/// it is kept once it has stayed the same for `SETTLE`, in one write for all
/// its steps, and when its service stops.
#[derive(Debug, Default)]
pub struct Unsaved<T>(Option<(T, Instant)>);

impl<T> Unsaved<T> {
    /// The latest choice, due to be kept `SETTLE` from `now`.
    pub fn set(&mut self, value: T, now: Instant) {
        self.0 = Some((value, now + SETTLE));
    }

    /// When the choice is due to be kept, if one waits.
    pub fn due(&self) -> Option<Instant> {
        self.0.as_ref().map(|(_, due)| *due)
    }

    /// The choice to keep, once it has settled.
    pub fn settled(&mut self, now: Instant) -> Option<T> {
        self.due()
            .filter(|due| now >= *due)
            .and_then(|_| self.take())
    }

    /// The choice to keep, settled or not, as when the service stops.
    pub fn take(&mut self) -> Option<T> {
        self.0.take().map(|(value, _)| value)
    }
}

/// Use the shipped layout for menu saves too. Each optional example stays
/// commented until the user chooses a value for that setting.
fn formatted(saved: &Saved) -> io::Result<String> {
    let mut values = toml::Table::try_from(saved).map_err(io::Error::other)?;
    let mut text = String::new();
    for line in include_str!(concat!(env!("OUT_DIR"), "/settings.layout")).lines() {
        let key = line
            .strip_prefix("# ")
            .and_then(|example| example.split_once(" = "))
            .map_or(line, |(key, _)| key);
        if let Some(value) = values.remove(key) {
            text.push_str(&format!("{key} = {value}"));
        } else if line.is_empty() || line.starts_with('#') {
            text.push_str(line);
        } else {
            continue;
        }
        text.push('\n');
    }
    // Retain legacy dpi and any settings added before their documentation.
    text.push_str(&toml::to_string(&values).map_err(io::Error::other)?);
    Ok(text)
}

/// Written beside, then renamed, so that a power cut leaves the old file or
/// the new one.
fn write(path: &Path, saved: &Saved) -> io::Result<()> {
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory)?;
    }
    let partial = path.with_extension("tmp");
    fs::write(&partial, formatted(saved)?)?;
    fs::rename(partial, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_preferences_load_and_leave_projection_geometry_to_its_config_files() {
        let saved: Saved = toml::from_str(include_str!("../../../config/settings.toml")).unwrap();
        // Wireless mode is on as shipped.
        assert!(saved.wireless_android_auto);
        assert_eq!(saved.reverse_view, ReverseView::Pdc);
        assert!(saved.auto_switch);
        assert_eq!(
            (saved.aspect_ratio, saved.ui_size, saved.video_codec),
            (None, None, None)
        );
        assert_eq!(
            formatted(&saved).unwrap(),
            include_str!("../../../config/settings.toml").replace("\r\n", "\n")
        );
    }

    #[test]
    fn menu_saves_keep_the_guidance_and_only_enable_selected_overrides() {
        let mut saved = Saved {
            ui_size: Some(UiSize::Small),
            default_phone: Some("64:9D:38:E1:B6:24".into()),
            ..Saved::default()
        };
        let text = formatted(&saved).unwrap();
        assert_eq!(toml::from_str::<Saved>(&text).unwrap(), saved);
        assert!(text.contains("\nui_size = \"small\"\n"));
        assert!(!text.contains("# ui_size ="));
        assert!(text.contains("# video_codec ="));
        assert!(text.contains("\ndefault_phone = \"64:9D:38:E1:B6:24\"\n"));

        saved.default_phone = None;
        saved.ui_size = None;
        saved.dpi = Some(120);
        let text = formatted(&saved).unwrap();
        assert_eq!(toml::from_str::<Saved>(&text).unwrap(), saved);
        assert!(text.contains("# ui_size ="));
        assert!(text.contains("# default_phone ="));
        assert!(!text.contains("64:9D:38:E1:B6:24"));
    }

    #[test]
    fn the_ui_size_or_an_older_valid_dpi_overrides_the_config() {
        for (file, expected) in [
            ("", 200),
            ("ui_size = \"small\"", 140),
            ("ui_size = \"normal\"", 160),
            // A file from before ui_size, whatever its DPI.
            ("dpi = 140", 140),
            ("dpi = 120", 120),
            ("dpi = 0", 200),
            ("dpi = 1001", 200),
            ("dpi = 120\nui_size = \"small\"", 140),
        ] {
            let saved: Saved = toml::from_str(file).unwrap();
            assert_eq!(saved.effective_dpi(200), expected, "{file}");
        }
    }

    #[test]
    fn a_level_is_kept_once_it_has_settled() {
        let start = Instant::now();
        let step = Duration::from_millis(40);
        let mut level = Unsaved::default();
        assert_eq!((level.due(), level.settled(start)), (None, None));
        // A held key: each step puts the write off.
        level.set(70u8, start);
        level.set(71, start + step);
        assert_eq!(level.due(), Some(start + step + SETTLE));
        assert_eq!(level.settled(start + SETTLE), None);
        // Settled: the last step is kept, once.
        assert_eq!(level.settled(start + step + SETTLE), Some(71));
        assert_eq!(level.settled(start + step + SETTLE), None);
        // The service stops before it has settled: kept all the same.
        level.set(72, start);
        assert_eq!((level.take(), level.take()), (Some(72), None));
    }

    #[test]
    fn each_change_keeps_the_others() {
        let dir =
            std::env::temp_dir().join(format!("navbridge-settings-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("state/settings.toml");
        let settings = Settings::new(&path);
        assert_eq!(settings.saved(), Saved::default());
        settings.update(|saved| saved.wireless_android_auto = true);
        settings.update(|saved| saved.ui_size = Some(UiSize::Small));
        settings.update(|saved| saved.video_codec = Some(CodecChoice::Auto));
        settings.update(|saved| saved.volume = Some(70));
        settings.update(|saved| saved.theme = Theme::Blue);
        settings.update(|saved| saved.auto_switch = true);
        settings.update(|saved| saved.reverse_view = ReverseView::Pdc);
        settings.update(|saved| saved.car_model = CarModel::E39);
        settings.update(|saved| saved.aspect_ratio = Some(AspectRatio::FourThree));
        settings.update(|saved| saved.gnss_rate_hz = Some(5));
        settings.update(|saved| saved.call_volume_db = 6);
        settings.update(|saved| saved.default_phone = Some("64:9D:38:E1:B6:24".into()));
        assert_eq!(
            settings.saved(),
            Saved {
                wireless_android_auto: true,
                ui_size: Some(UiSize::Small),
                dpi: None,
                video_codec: Some(CodecChoice::Auto),
                volume: Some(70),
                microphone: None,
                call_volume_db: 6,
                theme: Theme::Blue,
                auto_switch: true,
                reverse_view: ReverseView::Pdc,
                car_model: CarModel::E39,
                aspect_ratio: Some(AspectRatio::FourThree),
                gnss_rate_hz: Some(5),
                default_phone: Some("64:9D:38:E1:B6:24".into()),
            }
        );
        // The next start reads them all from the file.
        assert_eq!(Settings::new(&path).saved(), settings.saved());
        let file = fs::read_to_string(&path).unwrap();
        assert!(file.contains("theme = \"blue\""));
        assert!(file.contains("reverse_view = \"pdc\""));
        assert!(file.contains("car_model = \"e39\""));
        assert!(file.contains("ui_size = \"small\""));
        assert!(file.contains("video_codec = \"auto\""));
        assert!(file.contains("aspect_ratio = \"4:3\""));
        assert!(file.contains("gnss_rate_hz = 5"));
        // A change to what was already chosen leaves the file as it is.
        fs::remove_file(&path).unwrap();
        settings.update(|saved| saved.theme = Theme::Blue);
        assert!(!path.exists());
        // A file from before, with wireless mode and the frame rate it no
        // longer keeps, still reads.
        fs::write(&path, "wireless_android_auto = true\nfps = 30\n").unwrap();
        let saved = Settings::new(&path).saved();
        assert!(saved.wireless_android_auto);
        assert_eq!(
            (
                saved.ui_size,
                saved.video_codec,
                saved.volume,
                saved.call_volume_db
            ),
            (None, None, None, 0)
        );
        assert_eq!(saved.theme, Theme::Amber);
        // Off unless chosen: the board keeps the navigation's picture.
        assert!(!saved.auto_switch);
        // Nothing in reverse unless chosen.
        assert_eq!(saved.reverse_view, ReverseView::None);
        assert_eq!(saved.car_model, CarModel::Sedan);
        assert_eq!(saved.aspect_ratio, None);
        assert_eq!(saved.gnss_rate_hz, None);
        assert_eq!(saved.default_phone, None);
        // A codec chosen before Auto was one still reads.
        fs::write(&path, "video_codec = \"h265\"\n").unwrap();
        let saved = Settings::new(&path).saved();
        assert_eq!(saved.video_codec, Some(CodecChoice::H265));
        // A body type, for a car the list has no model of.
        fs::write(&path, "car_model = \"suv\"\n").unwrap();
        assert_eq!(Settings::new(&path).saved().car_model, CarModel::Suv);
        fs::write(&path, "car_model = \"touring\"\n").unwrap();
        assert_eq!(Settings::new(&path).saved().car_model, CarModel::Touring);
        // Default, a choice there was before, reads as Sedan.
        fs::write(&path, "car_model = \"default\"\n").unwrap();
        assert_eq!(Settings::new(&path).saved().car_model, CarModel::Sedan);
        fs::remove_dir_all(dir).unwrap();
    }
}
