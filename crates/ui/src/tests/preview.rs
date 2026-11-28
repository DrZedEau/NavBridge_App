//! Renders the screens as the panel shows them, with sample data, into PPM
//! images in /tmp: `cargo test -p navbridge-ui --features navbridge-ui/direct-kms
//! -- --ignored preview`.

use std::cell::RefCell;
use std::rc::Rc;

use crate::pdc::PDC_NOTHING;
use crate::{render::*, settings_page::*, state::*, AppWindow};
use navbridge_common::{
    CameraState, GnssSnapshot, GnssStatus, MemoryUsage, Position, ReverseView, Satellites,
    StreamFormat, VehicleSnapshot, UI_HEIGHT, UI_WIDTH, UI_WIDTH_4_3,
};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::ComponentHandle;

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

#[test]
#[ignore = "writes preview images to /tmp"]
fn preview() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    window.set_size(slint::PhysicalSize::new(UI_WIDTH, UI_HEIGHT));
    let ui = AppWindow::new().unwrap();
    ui.show().unwrap();

    let mut state = UiState {
        core_connected: true,
        ..UiState::default()
    };
    let snapshot = &mut state.snapshot;
    snapshot.bluetooth.ready = true;
    snapshot.bluetooth.pairing = true;
    snapshot.bluetooth.pairing_seconds = 95;
    snapshot.bluetooth.name = "NavBridge-984B".into();
    snapshot.wireless.enabled = true;
    snapshot.wireless.hotspot = true;
    snapshot.wireless.status = "Hotspot NavBridge-984B is on (5 GHz, channel 36)".into();
    snapshot.gnss = GnssSnapshot {
        receiver: Some("u-blox (ttyACM1)".into()),
        status: GnssStatus::Fix3d,
        satellites: Some(Satellites {
            used: 9,
            visible: 14,
        }),
        position: Some(Position {
            latitude: 48.85837,
            longitude: 2.29448,
        }),
        altitude_m: Some(35.0),
        speed_kmh: Some(36.0),
        hdop: Some(0.9),
        utc: Some("2026-09-20T12:05:31.000Z".into()),
    };
    snapshot.usb.selected = Some(navbridge_common::UsbDeviceInfo {
        product: "Pixel 10".into(),
        ..Default::default()
    });
    snapshot.projection.dpi = 160;
    snapshot.projection.decoder = "FFmpeg 7.1.5 h264 (software)".into();
    snapshot.system.cpu_percent = Some(12.5);
    snapshot.system.memory = Some(MemoryUsage {
        used_kib: 1_258_291,
        total_kib: 8_283_750,
    });
    snapshot.system.cpu_temp_c = Some(52.3);
    snapshot.system.audio.codec = Some("USB audio CODEC (08bb:2902)".into());
    snapshot.system.usb_devices = vec![
        "Google Inc. Android Open Accessory device".into(),
        "U-Blox AG [u-blox 7]".into(),
        "Texas Instruments PCM2912A Audio Codec".into(),
        "Arduino SA Arduino Micro".into(),
    ];
    snapshot.system.audio.output = Some(StreamFormat {
        channels: 2,
        rate: 48000,
    });
    snapshot.system.audio.input = Some(StreamFormat {
        channels: 1,
        rate: 16000,
    });
    snapshot.system.audio.volume_percent = Some(75);
    snapshot.system.audio.call_volume_db = Some(6);
    snapshot.system.audio.microphone_percent = Some(48);
    // Two paired phones; the first, in a wireless session.
    snapshot.bluetooth.phones = vec![
        navbridge_common::BluetoothPhone {
            address: "64:9D:38:E1:B6:24".into(),
            name: "Pixel 10".into(),
        },
        navbridge_common::BluetoothPhone {
            address: "A0:B1:C2:D3:E4:F5".into(),
            name: "Galaxy S25 Ultra".into(),
        },
    ];
    snapshot.projection.phone_name = "Pixel 10".into();
    state.video = Some(VideoSettings {
        width: 800,
        height: 480,
    });
    let snapshot = &mut state.snapshot;
    snapshot.vehicle = VehicleSnapshot {
        status: "Receiving".into(),
        interface: true,
        frames: 1234,
        bad_lines: 0,
        ignition: Some(navbridge_common::Ignition::On),
        speed_kmh: Some(88),
        rpm: Some(2400),
        coolant_c: Some(90),
        outside_c: Some(14),
        range_km: Some(512),
        consumption_dl: Some(98),
        handbrake: Some(false),
        low_beam: Some(false),
        reverse: Some(false),
        // Something close behind on the left, a wall further back, and a
        // post ahead.
        pdc: Some(navbridge_common::PdcDistances {
            front: [PDC_NOTHING, 120, 95, PDC_NOTHING],
            rear: [45, 28, 64, PDC_NOTHING],
        }),
    };
    // The Pi's clock is synchronized: Set car clock shows the time it gives.
    snapshot.clock_synced = true;
    snapshot.camera = Some(CameraState::Missing);
    for (name, screen, page) in [
        // Each Phone page follows another screen, so that its switch is
        // drawn as it ends up, not as its animation starts.
        ("menu", Screen::Menu, 0),
        ("phone", Screen::Phone, 0),
        ("settings", Screen::Settings, 0),
        ("phone-waiting", Screen::Phone, 0),
        ("settings-open", Screen::Settings, 0),
        ("phone-off", Screen::Phone, 0),
        ("settings-dpi", Screen::Settings, 0),
        ("system-module", Screen::System, 0),
        ("system-video", Screen::System, 1),
        ("system-gnss", Screen::System, 2),
        ("system-ibus", Screen::System, 3),
        ("settings-theme", Screen::Settings, 0),
        ("settings-aspect", Screen::Settings, 0),
        ("settings-phone", Screen::Settings, 0),
        ("settings-wireless", Screen::Settings, 0),
        ("settings-ibus", Screen::Settings, 0),
        ("menu-blue", Screen::Menu, 0),
        ("settings-green", Screen::Settings, 0),
        ("menu-green", Screen::Menu, 0),
        ("reverse", Screen::Phone, 0),
        ("reverse-camera", Screen::Phone, 0),
        // The PDC's page with each model's own drawing.
        ("reverse-e85", Screen::Phone, 0),
        ("reverse-e86", Screen::Phone, 0),
        ("reverse-e46", Screen::Phone, 0),
        ("reverse-e38", Screen::Phone, 0),
        ("reverse-e39", Screen::Phone, 0),
        ("reverse-e83", Screen::Phone, 0),
        ("pairing", Screen::Menu, 0),
    ] {
        stage(&mut state, name);
        state.screen = screen;
        state.system_page = page;
        render_state(&ui, &state);
        capture(&ui, &window, name, (UI_WIDTH, UI_HEIGHT));
    }
    // Taps reach their callbacks: a menu tile, a page's title, a row.
    let taps = Rc::new(RefCell::new(Vec::new()));
    let log = |taps: &Rc<RefCell<Vec<String>>>| Rc::clone(taps);
    let t = log(&taps);
    ui.on_tile_tapped(move |index| t.borrow_mut().push(format!("tile {index}")));
    let t = log(&taps);
    ui.on_back_tapped(move || t.borrow_mut().push("back".into()));
    let t = log(&taps);
    ui.on_settings_page_tapped(move |index| t.borrow_mut().push(format!("page {index}")));
    let t = log(&taps);
    ui.on_setting_tapped(move |index, half| t.borrow_mut().push(format!("row {index} {half}")));
    let tap = |x: f32, y: f32| {
        let position = slint::LogicalPosition::new(x, y);
        let button = slint::platform::PointerEventButton::Left;
        window.dispatch_event(slint::platform::WindowEvent::PointerPressed { position, button });
        window.dispatch_event(slint::platform::WindowEvent::PointerReleased { position, button });
    };
    // The pairing code, drawn last, keeps taps from the menu beneath.
    state.screen = Screen::Menu;
    render_state(&ui, &state);
    tap(200.0, 120.0);
    assert!(taps.borrow().is_empty());
    state.snapshot.bluetooth.confirm = None;
    render_state(&ui, &state);
    tap(200.0, 120.0);
    // Settings' list: its title, then each of its five lines.
    state.screen = Screen::Settings;
    state.settings_page = None;
    state.settings_editing = false;
    render_state(&ui, &state);
    tap(40.0, 15.0);
    for y in [52.0, 92.0, 132.0, 172.0, 212.0] {
        tap(200.0, y);
    }
    // The Wireless page: its four rows, below them nothing, then its title.
    open_settings_page(&mut state, SettingsPage::Wireless);
    render_state(&ui, &state);
    for y in [52.0, 92.0, 132.0, 172.0, 212.0] {
        tap(200.0, y);
    }
    tap(40.0, 15.0);
    // The speakers' volume, open: its label, its value's left and right.
    open_settings_page(&mut state, SettingsPage::Audio);
    state.settings_editing = true;
    render_state(&ui, &state);
    for x in [100.0, 258.0, 348.0] {
        tap(x, 52.0);
    }
    // The automatic switch, Reverse, Car and Set car clock.
    open_settings_page(&mut state, SettingsPage::Ibus);
    render_state(&ui, &state);
    for y in [52.0, 92.0, 132.0, 172.0] {
        tap(200.0, y);
    }
    assert_eq!(
        *taps.borrow(),
        [
            "tile 1", "back", "page 0", "page 1", "page 2", "page 3", "page 4", "row 2 0",
            "row 3 0", "row 4 0", "row 5 0", "back", "row 6 0", "row 6 -1", "row 6 1", "row 11 0",
            "row 12 0", "row 13 0", "row 14 0"
        ]
    );
    state.settings_page = None;
    state.settings_editing = false;

    // As a PC window draws them at frontend.toml's scale = 2: the screens
    // the README shows, from docs/screenshots.
    window.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor: 2.0 });
    window.set_size(slint::PhysicalSize::new(UI_WIDTH * 2, UI_HEIGHT * 2));
    ui.set_double_size(true);
    for (name, screen, page) in [
        ("menu", Screen::Menu, 0),
        ("phone", Screen::Phone, 0),
        ("settings", Screen::Settings, 0),
        ("pairing", Screen::Menu, 0),
        ("system-module", Screen::System, 0),
        ("system-video", Screen::System, 1),
        ("system-gnss", Screen::System, 2),
        ("system-ibus", Screen::System, 3),
        ("reverse", Screen::Phone, 0),
    ] {
        stage(&mut state, name);
        state.screen = screen;
        state.system_page = page;
        render_state(&ui, &state);
        capture(
            &ui,
            &window,
            &format!("{name}-800x480"),
            (UI_WIDTH * 2, UI_HEIGHT * 2),
        );
    }

    // On a 4:3 panel, as Settings' Aspect ratio chooses: every screen, and
    // the taps that reach the right of the narrower layout.
    window.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
    window.set_size(slint::PhysicalSize::new(UI_WIDTH_4_3, UI_HEIGHT));
    ui.set_double_size(false);
    state.set_aspect_ratio(navbridge_common::AspectRatio::FourThree);
    for (name, screen, page) in [
        ("menu", Screen::Menu, 0),
        ("phone", Screen::Phone, 0),
        ("settings", Screen::Settings, 0),
        ("phone-off", Screen::Phone, 0),
        ("settings-open", Screen::Settings, 0),
        ("settings-phone", Screen::Settings, 0),
        ("settings-theme", Screen::Settings, 0),
        ("settings-aspect", Screen::Settings, 0),
        ("settings-wireless", Screen::Settings, 0),
        ("settings-ibus", Screen::Settings, 0),
        ("system-module", Screen::System, 0),
        ("system-video", Screen::System, 1),
        ("system-gnss", Screen::System, 2),
        ("system-ibus", Screen::System, 3),
        ("reverse", Screen::Phone, 0),
        ("reverse-camera", Screen::Phone, 0),
        ("pairing", Screen::Menu, 0),
    ] {
        stage(&mut state, name);
        state.screen = screen;
        state.system_page = page;
        render_state(&ui, &state);
        capture(
            &ui,
            &window,
            &format!("{name}-320x240"),
            (UI_WIDTH_4_3, UI_HEIGHT),
        );
    }
    stage(&mut state, "menu");
    state.screen = Screen::Menu;
    render_state(&ui, &state);
    taps.borrow_mut().clear();
    tap(30.0, 120.0);
    tap(160.0, 120.0);
    tap(290.0, 120.0);
    // Settings' last line, then on the Audio page its last row and, open,
    // the speakers' value's left and right.
    state.screen = Screen::Settings;
    state.settings_page = None;
    render_state(&ui, &state);
    tap(160.0, 212.0);
    open_settings_page(&mut state, SettingsPage::Audio);
    render_state(&ui, &state);
    tap(160.0, 132.0);
    state.settings_editing = true;
    render_state(&ui, &state);
    tap(208.0, 52.0);
    tap(288.0, 52.0);
    assert_eq!(
        *taps.borrow(),
        ["tile 0", "tile 1", "tile 2", "page 4", "row 7 0", "row 5 -1", "row 5 1"]
    );
    state.settings_page = None;
    state.settings_editing = false;

    // And back while the UI runs: the page's width follows the state.
    state.set_aspect_ratio(navbridge_common::AspectRatio::Wide);
    render_state(&ui, &state);
    assert_eq!(ui.get_page_width(), UI_WIDTH as f32);
}

/// Sets up the sample state a preview `name` shows, beyond its screen and
/// page.
fn stage(state: &mut UiState, name: &str) {
    // Settings' list, or the page of the row a preview shows.
    let row = match name {
        // The speakers' volume, opened to change it.
        "settings-open" => Some(Setting::Volume),
        "settings-dpi" => Some(Setting::Dpi),
        "settings-theme" => Some(Setting::Theme),
        "settings-aspect" => Some(Setting::AspectRatio),
        // The default phone, opened, with a long name; and Connect,
        // once Disconnect has ended the session.
        "settings-phone" => Some(Setting::DefaultPhone),
        // The Audio page's last row.
        "settings-green" => Some(Setting::Microphone),
        "settings-wireless" => Some(Setting::Hotspot),
        "settings-ibus" => Some(Setting::AutoSwitch),
        _ => None,
    };
    state.settings_choice = 0;
    state.settings_page = None;
    if let Some(row) = row {
        open_settings_page(state, page(row));
        state.settings_index = place(row);
    }
    state.settings_editing = matches!(name, "settings-open" | "settings-phone");
    let bluetooth = &mut state.snapshot.bluetooth;
    bluetooth.default_phone = Some(if name == "settings-phone" {
        "A0:B1:C2:D3:E4:F5".into()
    } else {
        "64:9D:38:E1:B6:24".into()
    });
    bluetooth.paused = name == "settings-phone";
    // A wireless session, where the hotspot is on.
    state.snapshot.projection.wireless = !matches!(name, "settings-dpi" | "settings-phone");
    // The other themes.
    state.snapshot.theme = match name {
        "settings-theme" | "menu-blue" => navbridge_common::Theme::Blue,
        "settings-green" | "menu-green" => navbridge_common::Theme::Green,
        _ => navbridge_common::Theme::Amber,
    };
    // And the hotspot's switch off, on an unchosen row of the Wireless page;
    // on the Phone page, pairing open, then not, then the hotspot off.
    state.snapshot.wireless.enabled = !matches!(name, "settings-phone" | "phone-off");
    state.snapshot.bluetooth.pairing = name == "phone";
    // The automatic switch on, on its chosen row.
    state.snapshot.auto_switch = name == "settings-ibus";
    // The hotspot's password shown, on the Wireless page: its I, l and 1,
    // and O, o and 0 apart.
    let wireless = &mut state.snapshot.wireless;
    wireless.show_password = name == "settings-wireless";
    wireless.password = wireless
        .show_password
        .then(|| "Il1O0oK7mQ2pL9vR4tW8".into());
    // The car in reverse, over the Phone page: the PDC's page, then the
    // camera's while it has no picture.
    state.snapshot.vehicle.reverse = Some(name.starts_with("reverse"));
    state.snapshot.reverse_view = match name {
        "reverse-camera" | "settings-ibus" => ReverseView::Camera,
        _ if name.starts_with("reverse") => ReverseView::Pdc,
        _ => ReverseView::None,
    };
    // A car of the list, on the IBUS Integration page; on the PDC's page,
    // each model's own drawing, reverse-e39 the E39's.
    use navbridge_common::CarModel;
    state.snapshot.car_model = match name {
        "settings-ibus" => CarModel::E39,
        _ => CarModel::ALL
            .into_iter()
            .find(|model| name == format!("reverse-{}", model.name().to_lowercase()))
            .unwrap_or(CarModel::Default),
    };
    state.snapshot.bluetooth.confirm =
        (name == "pairing").then(|| navbridge_common::PairingRequest {
            device: "Pixel 10".into(),
            code: "042137".into(),
        });
}

/// Draws the window, at its `size` in pixels, into /tmp/navbridge-NAME.ppm.
fn capture(ui: &AppWindow, window: &MinimalSoftwareWindow, name: &str, size: (u32, u32)) {
    let (width, height) = size;
    ui.set_clock("14:05".into());
    let mut pixels = vec![slint::Rgb8Pixel::default(); (width * height) as usize];
    // A switch that changed starts sliding as it is drawn: drawn again until
    // it is there, as the panel shows it a moment later.
    loop {
        ui.window().request_redraw();
        window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, width as usize);
        });
        if !window.has_active_animations() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        slint::platform::update_timers_and_animations();
    }
    let mut image = format!("P6\n{width} {height}\n255\n").into_bytes();
    for pixel in &pixels {
        image.extend_from_slice(&[pixel.r, pixel.g, pixel.b]);
    }
    let path = format!("/tmp/navbridge-{name}.ppm");
    std::fs::write(&path, image).unwrap();
    println!("{path}");
}
