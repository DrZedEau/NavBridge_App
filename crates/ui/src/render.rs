//! Render the active projection or reverse view, or until a phone's picture
//! shows, the splash, from which NavBridge's own menu opens with a real CD
//! changer; over them, how to open the settings page.

use crate::pdc;
use crate::projection::{refresh_camera, refresh_projection};
use crate::state::UiState;
use crate::{AppWindow, MenuItem, Palette, Theme};
use navbridge_common::{CameraState, ProjectionPhase, ReverseView, WebPage};
use qrcodegen::{QrCode, QrCodeEcc};
use slint::{ComponentHandle, Image, Model, ModelRc, Rgb8Pixel, SharedPixelBuffer, VecModel};

pub(crate) fn render_state(ui: &AppWindow, state: &UiState) {
    ui.set_page_width(state.ui_width() as f32);
    ui.set_reversing(state.reversing());
    ui.global::<Palette>()
        .set_theme(match state.snapshot.theme {
            navbridge_common::Theme::Amber => Theme::Amber,
            navbridge_common::Theme::Blue => Theme::Blue,
            navbridge_common::Theme::Green => Theme::Green,
        });
    ui.set_idle_status(idle_text(state).into());
    ui.set_show_connections(state.show_connections());
    ui.set_show_menu(state.show_menu());
    if state.show_menu() {
        let view = state.menu.view(&state.snapshot.phones);
        ui.set_menu_grid(view.grid);
        ui.set_menu_title(view.title.into());
        let items = view
            .items
            .into_iter()
            .map(|(label, value)| MenuItem {
                label: label.into(),
                value: value.into(),
            })
            .collect();
        if let Some(list) = update_list(&ui.get_menu_items(), items) {
            ui.set_menu_items(list);
        }
        ui.set_menu_selected(view.selected as i32);
    }
    let page = state.web_page.as_ref().filter(|_| state.show_web_code());
    if let Some(page) = page {
        show_web_page(ui, page);
    }
    ui.set_show_web_code(page.is_some());
    if state.reversing() {
        ui.set_reverse_camera(state.snapshot.reverse_view == ReverseView::Camera);
        ui.set_camera_status(camera_text(state.snapshot.camera.as_ref()).into());
        let zones = pdc::zones(state.ui_width(), state.snapshot.vehicle.pdc);
        if let Some(list) = update_list(&ui.get_pdc_zones(), zones) {
            ui.set_pdc_zones(list);
        }
        ui.set_pdc_car_box(pdc::car_box(state.ui_width()));
        ui.set_car_model(pdc::drawing(state.snapshot.car_model));
    }
    refresh_projection(ui, state);
    refresh_camera(ui, state);
}

/// The settings page's address, and its QR code.
fn show_web_page(ui: &AppWindow, page: &WebPage) {
    // Shorter, and as good to type.
    let address = page.address.trim_start_matches("http://");
    if ui.get_web_address() == address {
        return;
    }
    ui.set_web_address(address.into());
    ui.set_web_qr(qr_code(&page.address).unwrap_or_default());
}

/// A QR code, one pixel for each module, with the white border it needs.
pub(crate) fn qr_code(text: &str) -> Option<Image> {
    const BORDER: i32 = 4;
    let code = QrCode::encode_text(text, QrCodeEcc::Low).ok()?;
    let side = code.size() + 2 * BORDER;
    let mut pixels = SharedPixelBuffer::<Rgb8Pixel>::new(side as u32, side as u32);
    for (at, pixel) in (0i32..).zip(pixels.make_mut_slice()) {
        let dark = code.get_module(at % side - BORDER, at / side - BORDER);
        *pixel = if dark {
            Rgb8Pixel::new(0, 0, 0)
        } else {
            Rgb8Pixel::new(255, 255, 255)
        };
    }
    Some(Image::from_rgb8(pixels))
}

/// Makes the list model `current` show `rows`: a row that differs is set, and
/// rows are added or removed at the end, so the others stay as they are. Gives
/// a new model to set in its place while `current` is not one this can change,
/// as before the first render.
pub(crate) fn update_list<T: Clone + PartialEq + 'static>(
    current: &ModelRc<T>,
    rows: Vec<T>,
) -> Option<ModelRc<T>> {
    let Some(list) = current.as_any().downcast_ref::<VecModel<T>>() else {
        return Some(ModelRc::new(VecModel::from(rows)));
    };
    while list.row_count() > rows.len() {
        list.remove(list.row_count() - 1);
    }
    let kept = list.row_count();
    let mut rows = rows.into_iter();
    for (index, row) in rows.by_ref().take(kept).enumerate() {
        if list.row_data(index).as_ref() != Some(&row) {
            list.set_row_data(index, row);
        }
    }
    list.extend(rows);
    None
}

/// What the splash says under its title: how an update goes, or the phone
/// link's state, Android Auto's or CarPlay's.
pub(crate) fn idle_text(state: &UiState) -> String {
    let projection = &state.snapshot.projection;
    if !state.core_connected {
        return "Starting".into();
    }
    if let Some(notice) = &state.snapshot.updating {
        return notice.clone();
    }
    // Its picture is ready, but it asked for the car's own screen.
    if projection.streaming {
        return if projection.phone_name.is_empty() {
            "Phone connected".into()
        } else {
            format!("Connected to {}", projection.phone_name)
        };
    }
    match projection.phase {
        ProjectionPhase::WaitingForPhone => "Waiting for a phone".into(),
        ProjectionPhase::Starting | ProjectionPhase::Running
            if projection.phone_name.is_empty() =>
        {
            "Connecting a phone".into()
        }
        ProjectionPhase::Starting | ProjectionPhase::Running => {
            format!("Connecting to {}", projection.phone_name)
        }
        ProjectionPhase::Error => projection.status.clone(),
    }
}

pub(crate) fn camera_text(camera: Option<&CameraState>) -> &'static str {
    match camera {
        Some(CameraState::Missing | CameraState::Failed(_)) => "No camera connected",
        Some(CameraState::Ready { .. } | CameraState::Showing { .. }) | None => "",
    }
}
