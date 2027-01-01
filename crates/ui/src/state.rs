//! The latest core snapshot and the input and frames held by the display.

use std::path::PathBuf;
use std::time::Instant;

use crate::menu::Menu;
use navbridge_common::{
    camera_frame_path, video_frame_path, AppSnapshot, AspectRatio, Changer, ClientCommand,
    NavigationKey, ReverseView, WebPage, DEFAULT_SOCKET_PATH, UI_HEIGHT, UI_WIDTH,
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
    /// The phone asked for the car's own screen: the menu, or the splash once
    /// that is closed, until AA - CarPlay is chosen or a phone starts anew.
    pub(crate) host_ui: bool,
    /// The settings page the core last had.
    pub(crate) web_page: Option<WebPage>,
    /// A button, or the road, sent that page's code away.
    pub(crate) web_hidden: bool,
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
            web_page: None,
            web_hidden: false,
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
        // The splash keeps its colours until the core is back.
        self.snapshot = AppSnapshot {
            theme: self.snapshot.theme,
            ..AppSnapshot::default()
        };
        self.clear_projection();
        self.menu = Menu::default();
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
            && !self.updating()
    }

    /// Phones are held off for an update, which the splash tells of.
    pub(crate) fn updating(&self) -> bool {
        self.snapshot.updating.is_some()
    }

    /// The car has a real CD changer, so the board's CD changer menu cannot
    /// show: NavBridge's own menu stands in for it.
    pub(crate) fn own_menu(&self) -> bool {
        self.core_connected && self.snapshot.vehicle.changer == Some(Changer::Real)
    }

    /// While no phone's picture or reverse view shows, the buttons are the
    /// menu's, or those of the splash, whose Connections opens it.
    pub(crate) fn menu_has_keys(&self) -> bool {
        self.own_menu() && !self.reversing() && !self.show_projection() && !self.updating()
    }

    /// The menu is open, in place of the splash.
    pub(crate) fn show_menu(&self) -> bool {
        self.menu_has_keys() && self.menu.shown
    }

    /// The splash has its Connections button.
    pub(crate) fn show_connections(&self) -> bool {
        self.menu_has_keys() && !self.menu.shown
    }

    /// Takes the snapshot's settings page, whose code shows whenever a phone
    /// starts to share its connection. Once the car moves, what it covers
    /// comes back for good, not only until the next stop.
    pub(crate) fn refresh_web_page(&mut self) {
        let now = self.snapshot.web_page.clone();
        let address = |page: &Option<WebPage>| page.as_ref().map(|page| page.address.clone());
        if address(&now) != address(&self.web_page) {
            self.web_hidden = false;
        }
        self.web_page = now;
        let moving = self.snapshot.vehicle.speed_kmh.is_some_and(|kmh| kmh > 0);
        self.web_hidden |= moving && self.web_code_covers();
    }

    /// The settings page's code would hide more than the splash: the phone's
    /// picture, the menu, or the button that opens it.
    pub(crate) fn web_code_covers(&self) -> bool {
        self.show_projection() || self.menu_has_keys()
    }

    /// How to open the settings page shows until the phone has opened it; over
    /// more than the splash, a button sends it away too.
    pub(crate) fn show_web_code(&self) -> bool {
        let waiting = self.web_page.as_ref().is_some_and(|page| !page.opened);
        self.core_connected
            && waiting
            && !self.reversing()
            && !(self.web_hidden && self.web_code_covers())
    }
}

pub(crate) type Commands = std::sync::mpsc::Sender<ClientCommand>;
