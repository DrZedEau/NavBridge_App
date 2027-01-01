//! Renders the splash, NavBridge's own menu, the settings page's code, an
//! update and the reverse view as the panel shows them, with sample data, into
//! PPM images in /tmp: `cargo test -p navbridge-ui --features
//! navbridge-ui/direct-kms -- --ignored preview`.

use std::rc::Rc;

use crate::{menu::Menu, render::render_state, state::UiState, AppWindow};
use navbridge_common::{
    AspectRatio, Changer, PdcDistances, ProjectionPhase, ReverseView, Theme, WebPage, UI_HEIGHT,
    UI_WIDTH,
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
    state.snapshot.projection.phase = ProjectionPhase::Starting;
    state.snapshot.projection.phone_name = "Pixel 10".into();
    render_state(&ui, &state);
    capture(&ui, &window, "splash", (UI_WIDTH, UI_HEIGHT));
    // In a car with a real CD changer, the splash's Connections button; on a
    // 4:3 panel too, under a long status.
    state.snapshot.vehicle.changer = Some(Changer::Real);
    render_state(&ui, &state);
    capture(&ui, &window, "connections", (UI_WIDTH, UI_HEIGHT));
    for (theme, name) in [(Theme::Blue, "splash-blue"), (Theme::Red, "splash-red")] {
        state.snapshot.theme = theme;
        render_state(&ui, &state);
        capture(&ui, &window, name, (UI_WIDTH, UI_HEIGHT));
    }
    state.snapshot.theme = Theme::Amber;
    state.snapshot.projection.phase = ProjectionPhase::Error;
    state.snapshot.projection.status =
        "The phone refused the connection: turn its Bluetooth off and on, then wait a little"
            .into();
    state.set_aspect_ratio(AspectRatio::FourThree);
    window.set_size(slint::PhysicalSize::new(320, UI_HEIGHT));
    render_state(&ui, &state);
    capture(&ui, &window, "connections-4-3", (320, UI_HEIGHT));
    state.snapshot.projection.phase = ProjectionPhase::Starting;
    state.set_aspect_ratio(AspectRatio::Wide);
    window.set_size(slint::PhysicalSize::new(UI_WIDTH, UI_HEIGHT));
    // The menu it opens, with pairing open and Pair phone selected.
    state.snapshot.phones.pairing_left = Some(118);
    state.menu = Menu {
        selected: 1,
        ..Menu::opened()
    };
    render_state(&ui, &state);
    capture(&ui, &window, "menu", (UI_WIDTH, UI_HEIGHT));
    // The settings page, while a phone shares its connection; on a 4:3 panel
    // too.
    state.snapshot.web_page = Some(WebPage {
        address: "http://192.168.144.255".into(),
        opened: false,
    });
    state.refresh_web_page();
    render_state(&ui, &state);
    capture(&ui, &window, "web-page", (UI_WIDTH, UI_HEIGHT));
    state.set_aspect_ratio(AspectRatio::FourThree);
    window.set_size(slint::PhysicalSize::new(320, UI_HEIGHT));
    render_state(&ui, &state);
    capture(&ui, &window, "web-page-4-3", (320, UI_HEIGHT));
    // The longest text of an update.
    state.snapshot.web_page.as_mut().unwrap().opened = true;
    state.snapshot.updating =
        Some("Downloading v0.10.0-beta.12: 100%\nKeep the ignition on, and the phone near".into());
    state.refresh_web_page();
    render_state(&ui, &state);
    capture(&ui, &window, "updating-4-3", (320, UI_HEIGHT));
    state.snapshot.updating = None;
    state.set_aspect_ratio(AspectRatio::Wide);
    window.set_size(slint::PhysicalSize::new(UI_WIDTH, UI_HEIGHT));
    state.snapshot.vehicle.reverse = Some(true);
    state.snapshot.reverse_view = ReverseView::Pdc;
    state.snapshot.vehicle.pdc = Some(PdcDistances {
        front: [255, 25, 55, 75],
        rear: [30, 60, 90, 255],
    });
    render_state(&ui, &state);
    capture(&ui, &window, "reverse-pdc", (UI_WIDTH, UI_HEIGHT));
}

/// Draws the window, at its `size` in pixels, into /tmp/navbridge-NAME.ppm.
fn capture(ui: &AppWindow, window: &MinimalSoftwareWindow, name: &str, size: (u32, u32)) {
    let (width, height) = size;
    let mut pixels = vec![slint::Rgb8Pixel::default(); (width * height) as usize];
    ui.window().request_redraw();
    window.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, width as usize);
    });
    let mut image = format!("P6\n{width} {height}\n255\n").into_bytes();
    for pixel in &pixels {
        image.extend_from_slice(&[pixel.r, pixel.g, pixel.b]);
    }
    let path = format!("/tmp/navbridge-{name}.ppm");
    std::fs::write(&path, image).unwrap();
    println!("{path}");
}

#[test]
fn display_switches_sources_without_waiting_for_another_frame() {
    use navbridge_common::VIDEO_FRAME_MAGIC;
    use std::fs;

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    window.set_size(slint::PhysicalSize::new(UI_WIDTH, UI_HEIGHT));
    let ui = AppWindow::new().unwrap();
    ui.show().unwrap();
    let dir = std::env::temp_dir().join(format!("navbridge-display-test-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let mut state = UiState {
        core_connected: true,
        frame_path: dir.join("video.rgba"),
        camera_path: dir.join("camera.rgba"),
        ..Default::default()
    };
    let frame = |color: [u8; 4]| {
        [
            VIDEO_FRAME_MAGIC.to_vec(),
            UI_WIDTH.to_le_bytes().to_vec(),
            UI_HEIGHT.to_le_bytes().to_vec(),
            1u64.to_le_bytes().to_vec(),
            color.repeat((UI_WIDTH * UI_HEIGHT) as usize),
        ]
        .concat()
    };
    fs::write(&state.frame_path, frame([255, 0, 0, 255])).unwrap();
    fs::write(&state.camera_path, frame([0, 255, 0, 255])).unwrap();
    let pixel = |state: &UiState| {
        render_state(&ui, state);
        let mut pixels = vec![slint::Rgb8Pixel::default(); (UI_WIDTH * UI_HEIGHT) as usize];
        ui.window().request_redraw();
        window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, UI_WIDTH as usize);
        });
        let p = pixels[pixels.len() / 2];
        [p.r, p.g, p.b]
    };

    // An idle display ignores files left on disk. A startup snapshot can
    // show an already-running projection, even before a frame notification.
    assert_eq!(pixel(&state), [0, 0, 0]);
    state.snapshot.projection.phone_connected = true;
    state.snapshot.projection.streaming = true;
    assert_eq!(pixel(&state), [255, 0, 0]);
    state.snapshot.reverse_view = ReverseView::Camera;
    state.snapshot.vehicle.reverse = Some(true);
    assert_eq!(pixel(&state), [0, 255, 0]);
    state.snapshot.vehicle.reverse = Some(false);
    assert_eq!(pixel(&state), [255, 0, 0]);
    state.disconnect_projection();
    assert_eq!(pixel(&state), [0, 0, 0]);
    fs::remove_dir_all(dir).unwrap();
}
