//! The latest core snapshot and the input and frames held by the display.

use std::path::PathBuf;
use std::time::Instant;

use crate::menu::Menu;
use navbridge_common::{
    camera_frame_path, video_frame_path, AppSnapshot, AspectRatio, Changer, ClientCommand,
    NavigationKey, ReverseView, DEFAULT_SOCKET_PATH, UI_HEIGHT, UI_WIDTH,
};

pub(crate) struct UiState {
    pub(crate) core_connected: bool,
    pub(crate) snapshot: AppSnapshot,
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
    /// NavBridge's own menu, in a car with a real CD changer.
    pub(crate) menu: Menu,
    /// The phone asked for the car's own screen: the menu, until AA -
    /// CarPlay is chosen or a phone starts anew.
    pub(crate) host_ui: bool,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            core_connected: false,
            snapshot: AppSnapshot::default(),
            held_navigation: None,
            video_sequence: std::cell::Cell::new(None),
            frame_size: (UI_WIDTH, UI_HEIGHT),
            frame_path: video_frame_path(DEFAULT_SOCKET_PATH),
            camera_path: camera_frame_path(DEFAULT_SOCKET_PATH),
            camera_sequence: std::cell::Cell::new(None),
            touch: None,
            touch_moved_at: None,
            menu: Menu::default(),
            host_ui: false,
        }
    }
}

impl UiState {
    /// The UI's layout width, whatever its scale: 400, or 320 on a 4:3 panel.
    pub(crate) fn ui_width(&self) -> u32 {
        self.frame_size.0 * UI_HEIGHT / self.frame_size.1
    }

    /// Lays the UI out in this shape, at the same scale.
    pub(crate) fn set_aspect_ratio(&mut self, aspect_ratio: AspectRatio) {
        let height = self.frame_size.1;
        self.frame_size = (aspect_ratio.ui_width() * height / UI_HEIGHT, height);
    }

    pub(crate) fn disconnect_projection(&mut self) {
        self.core_connected = false;
        self.snapshot = AppSnapshot::default();
        self.clear_projection();
        self.camera_sequence.set(None);
    }

    pub(crate) fn clear_projection(&mut self) {
        self.held_navigation = None;
        self.touch = None;
        self.touch_moved_at = None;
        self.host_ui = false;
        self.video_sequence.set(None);
    }

    pub(crate) fn reversing(&self) -> bool {
        self.core_connected
            && self.snapshot.vehicle.reverse == Some(true)
            && self.snapshot.reverse_view != ReverseView::None
    }

    pub(crate) fn show_projection(&self) -> bool {
        self.core_connected
            && self.snapshot.projection.streaming
            && !self.reversing()
            && !self.host_ui
    }

    /// The car has a real CD changer, so the board's CD changer menu cannot
    /// show: NavBridge's own menu stands in for it.
    pub(crate) fn own_menu(&self) -> bool {
        self.core_connected && self.snapshot.vehicle.changer == Some(Changer::Real)
    }

    /// The menu shows while no phone's picture or reverse view does.
    pub(crate) fn show_menu(&self) -> bool {
        self.own_menu() && !self.reversing() && !self.show_projection()
    }
}

pub(crate) type Commands = std::sync::mpsc::Sender<ClientCommand>;
