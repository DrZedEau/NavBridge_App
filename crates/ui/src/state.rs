//! What the UI shows and remembers: the screen, the core's last snapshot,
//! and what the phone still holds.

use std::path::PathBuf;
use std::time::Instant;

use crate::settings_page::SettingsPage;

use navbridge_common::{
    camera_frame_path, video_frame_path, AppSnapshot, AspectRatio, ClientCommand, NavigationKey,
    DEFAULT_SOCKET_PATH, UI_HEIGHT, UI_WIDTH, UI_WIDTH_4_3,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Screen {
    Menu = 0,
    /// The connected phone's screen: Android Auto's projection, the only one
    /// in this build, or while there is none, how far a phone has got.
    Phone = 1,
    System = 2,
    Settings = 3,
}

/// The menu's tiles, left to right: Phone, Settings, System.
pub(crate) const MENU_ITEMS: usize = 3;

/// System pages: module and USB, video and audio, GNSS, and the car's I-Bus.
pub(crate) const SYSTEM_PAGES: usize = 4;

/// The USB devices System lists, as many as the board has ports.
pub(crate) const USB_ROWS: usize = 4;

/// The projection video's size, which the core asks the phone for, from its
/// hello.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VideoSettings {
    pub(crate) width: u32,
    pub(crate) height: u32,
}

pub(crate) struct UiState {
    pub(crate) screen: Screen,
    pub(crate) menu_index: usize,
    /// Settings: the chosen line of its list, and the page opened from it,
    /// none while the list shows.
    pub(crate) settings_choice: usize,
    pub(crate) settings_page: Option<SettingsPage>,
    /// The chosen row on that page, by its place in `SETTINGS`, and whether
    /// Enter opened it to change it.
    pub(crate) settings_index: usize,
    pub(crate) settings_editing: bool,
    /// When Set car clock last gave the car its time, which it says for a
    /// moment.
    pub(crate) car_clock_sent: Option<Instant>,
    pub(crate) system_page: usize,
    pub(crate) core_connected: bool,
    pub(crate) projection_hidden_by_phone: bool,
    pub(crate) snapshot: AppSnapshot,
    pub(crate) video: Option<VideoSettings>,
    pub(crate) held_navigation: Option<NavigationKey>,
    pub(crate) video_sequence: std::cell::Cell<Option<u64>>,
    /// The size projection frames come in, and with it the UI's shape: the
    /// panel's 400x240 or 320x240, or twice that for a UI drawn twice as large.
    pub(crate) frame_size: (u32, u32),
    /// The core's projection frames, beside its socket.
    pub(crate) frame_path: PathBuf,
    /// The reverse camera's frames, beside them, and the last one shown.
    pub(crate) camera_path: PathBuf,
    pub(crate) camera_sequence: std::cell::Cell<Option<u64>>,
    /// Where a finger or the mouse holds the projection, in Android Auto's
    /// pixels, and when it last moved there.
    pub(crate) touch: Option<(u32, u32)>,
    pub(crate) touch_moved_at: Option<Instant>,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            screen: Screen::Menu,
            menu_index: 0,
            settings_choice: 0,
            settings_page: None,
            settings_index: 0,
            settings_editing: false,
            car_clock_sent: None,
            system_page: 0,
            core_connected: false,
            projection_hidden_by_phone: false,
            snapshot: AppSnapshot::default(),
            video: None,
            held_navigation: None,
            video_sequence: std::cell::Cell::new(None),
            frame_size: (UI_WIDTH, UI_HEIGHT),
            frame_path: video_frame_path(DEFAULT_SOCKET_PATH),
            camera_path: camera_frame_path(DEFAULT_SOCKET_PATH),
            camera_sequence: std::cell::Cell::new(None),
            touch: None,
            touch_moved_at: None,
        }
    }
}

impl UiState {
    /// The UI's layout width, whatever its scale: 400, or 320 on a 4:3 panel.
    pub(crate) fn ui_width(&self) -> u32 {
        self.frame_size.0 * UI_HEIGHT / self.frame_size.1
    }

    pub(crate) fn aspect_ratio(&self) -> AspectRatio {
        if self.ui_width() == UI_WIDTH_4_3 {
            AspectRatio::FourThree
        } else {
            AspectRatio::Wide
        }
    }

    /// Lays the UI out in this shape, at the same scale.
    pub(crate) fn set_aspect_ratio(&mut self, aspect_ratio: AspectRatio) {
        let height = self.frame_size.1;
        self.frame_size = (aspect_ratio.ui_width() * height / UI_HEIGHT, height);
    }

    pub(crate) fn disconnect_projection(&mut self) {
        self.core_connected = false;
        self.held_navigation = None;
        // The theme stays, so the colours do not change while the core restarts.
        self.snapshot = AppSnapshot {
            theme: self.snapshot.theme,
            ..AppSnapshot::default()
        };
        self.video = None;
        self.projection_hidden_by_phone = false;
        self.video_sequence.set(None);
    }
    pub(crate) fn show_projection(&self) -> bool {
        self.core_connected
            && self.screen == Screen::Phone
            && (self.snapshot.projection.phone_connected || self.snapshot.projection.streaming)
    }
}

pub(crate) type Commands = std::sync::mpsc::Sender<ClientCommand>;
