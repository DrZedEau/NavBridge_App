//! Puts the UI's state on screen: each page's texts, lights and values.

use crate::actions::reversing;
use crate::pdc;
use crate::projection::{read_frame_header, refresh_camera, refresh_projection};
use crate::settings_page::{
    default_phone, setting_switch, setting_text, settings_choice, settings_index, Setting,
    SETTINGS, SETTINGS_PAGES,
};
use crate::state::{Screen, UiState, VideoSettings, USB_ROWS};
use crate::{AppWindow, LedState, Palette, SettingsRow, Theme};
use navbridge_common::{
    AppSnapshot, CameraState, GnssSnapshot, GnssStatus, MemoryUsage, ReverseView, StreamFormat,
    VehicleSnapshot, UI_HEIGHT,
};
use slint::{ComponentHandle, Image, Model, ModelRc, VecModel};

/// Puts the state on screen, as each snapshot, key and tap changes it. Slint
/// skips a property set to the value it has; the lists keep their models,
/// whose rows change only where they differ, so that their items are not
/// made anew and redrawn each time.
pub(crate) fn render_state(ui: &AppWindow, state: &UiState) {
    ui.set_page_width(state.ui_width() as f32);
    if ui.get_screen() != state.screen as i32 {
        ui.set_video_active(false);
        ui.set_projection_frame(Image::default());
        let baseline = if state.screen == Screen::Phone {
            std::fs::File::open(&state.frame_path)
                .ok()
                .and_then(|mut file| read_frame_header(&mut file, state.frame_size).ok())
        } else {
            None
        };
        state.video_sequence.set(baseline);
    }
    ui.set_screen(state.screen as i32);
    ui.set_menu_index(state.menu_index as i32);
    ui.set_system_page(state.system_page as i32);
    ui.set_core_connected(state.core_connected);
    let (bt, wifi, gnss) = status_lights(&state.snapshot);
    ui.set_bt_led(bt);
    ui.set_wifi_led(wifi);
    ui.set_gnss_led(gnss);

    ui.set_phone_message(phone_message(state).into());

    let core =
        |value: &str| -> slint::SharedString { core_value(state.core_connected, value).into() };
    let [receiver, status, satellites, position, altitude, speed, hdop, utc] =
        gnss_rows(&state.snapshot.gnss);
    ui.set_gnss_receiver(core(&receiver));
    ui.set_gnss_status(core(&status));
    ui.set_gnss_satellites(core(&satellites));
    ui.set_gnss_position(core(&position));
    ui.set_gnss_altitude(core(&altitude));
    ui.set_gnss_speed(core(&speed));
    ui.set_gnss_hdop(core(&hdop));
    ui.set_gnss_utc(core(&utc));
    let system = &state.snapshot.system;
    ui.set_cpu_usage(or_na(system.cpu_percent.map(|percent| format!("{percent:.1}%"))).into());
    ui.set_ram_usage(or_na(system.memory.map(memory_text)).into());
    ui.set_cpu_temperature(or_na(system.cpu_temp_c.map(|c| format!("{c:.1} °C"))).into());
    let devices: Vec<slint::SharedString> = usb_rows(&state.snapshot, state.core_connected)
        .into_iter()
        .map(Into::into)
        .collect();
    if let Some(list) = update_list(&ui.get_usb_devices(), devices) {
        ui.set_usb_devices(list);
    }
    // On the panel, the window takes the display mode; until it is shown, the
    // size this UI is designed for.
    let size = ui.window().size();
    let (width, height) = if size.width > 0 && size.height > 0 {
        (size.width, size.height)
    } else {
        (state.ui_width(), UI_HEIGHT)
    };
    ui.set_ui_resolution(format!("{width}x{height}").into());
    ui.set_projection_resolution(projection_resolution(state.video).into());
    ui.set_projection_decoder(core(&state.snapshot.projection.decoder));
    let audio = &state.snapshot.system.audio;
    let present = state.core_connected && audio.codec.is_some();
    let (output_type, output_rate) = stream_text(audio.output, present, state.core_connected);
    ui.set_audio_output_type(output_type.into());
    ui.set_audio_output_rate(output_rate.into());
    let (input_type, input_rate) = stream_text(audio.input, present, state.core_connected);
    ui.set_audio_input_type(input_type.into());
    ui.set_audio_input_rate(input_rate.into());
    // Settings: its list, or the page open from it, under the page's title.
    let pages: Vec<slint::SharedString> = SETTINGS_PAGES
        .iter()
        .map(|page| page.title().into())
        .collect();
    if let Some(list) = update_list(&ui.get_settings_pages(), pages) {
        ui.set_settings_pages(list);
    }
    ui.set_settings_choice(settings_choice(state) as i32);
    ui.set_settings_page_open(state.settings_page.is_some());
    ui.set_settings_title(
        state
            .settings_page
            .map_or("Settings", |page| page.title())
            .into(),
    );
    let rows: Vec<SettingsRow> = state
        .settings_page
        .map_or(0..0, |page| page.places())
        .map(|index| {
            let row = SETTINGS[index];
            let (label, value) = setting_text(state, row);
            let switch = setting_switch(state, row);
            SettingsRow {
                index: index as i32,
                label: label.into(),
                value: value.into(),
                toggle: switch.is_some(),
                on: switch.unwrap_or(false),
                mono: row == Setting::Password,
            }
        })
        .collect();
    if let Some(list) = update_list(&ui.get_settings_rows(), rows) {
        ui.set_settings_rows(list);
    }
    ui.set_settings_index(settings_index(state) as i32);
    ui.global::<Palette>()
        .set_theme(match state.snapshot.theme {
            navbridge_common::Theme::Amber => Theme::Amber,
            navbridge_common::Theme::Blue => Theme::Blue,
            navbridge_common::Theme::Green => Theme::Green,
        });
    ui.set_settings_editing(state.settings_editing);
    ui.set_pair_option(pair_option(state));
    ui.set_pairing(state.snapshot.bluetooth.pairing);
    let pairing = state.snapshot.bluetooth.confirm.as_ref();
    ui.set_pairing_request(pairing.is_some());
    ui.set_reversing(reversing(state));
    // The reverse page: the camera, or the PDC's car and its sensors' fields.
    ui.set_reverse_camera(state.snapshot.reverse_view == ReverseView::Camera);
    ui.set_camera_status(camera_text(state.snapshot.camera.as_ref()).into());
    let zones = pdc::zones(state.ui_width(), state.snapshot.vehicle.pdc);
    if let Some(list) = update_list(&ui.get_pdc_zones(), zones) {
        ui.set_pdc_zones(list);
    }
    ui.set_pdc_car_box(pdc::car_box(state.ui_width()));
    ui.set_car_model(pdc::drawing(state.snapshot.car_model));
    if let Some(request) = pairing {
        ui.set_pairing_device(request.device.clone().into());
        ui.set_pairing_code(spaced(&request.code).into());
    }
    let vehicle = &state.snapshot.vehicle;
    ui.set_vehicle_status(vehicle_status(vehicle, state.core_connected).into());
    ui.set_vehicle_speed(reading(vehicle.speed_kmh, "km/h").into());
    ui.set_vehicle_gnss_speed(gnss_speed(state.snapshot.gnss.speed_kmh).into());
    ui.set_vehicle_rpm(reading(vehicle.rpm, "rpm").into());
    ui.set_vehicle_coolant(reading(vehicle.coolant_c, "°C").into());
    ui.set_vehicle_outside(reading(vehicle.outside_c, "°C").into());
    ui.set_vehicle_range(kilometres(vehicle.range_km).into());
    ui.set_vehicle_consumption(consumption(vehicle.consumption_dl).into());
    // Frames that arrive while projection cannot be shown are skipped; pick up
    // the newest one as soon as it can be, without waiting for the phone.
    refresh_projection(ui, state);
    refresh_camera(ui, state);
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

pub(crate) fn available(value: &str) -> String {
    if value.trim().is_empty() {
        "n/a".into()
    } else {
        value.into()
    }
}

/// A reading's text, or "n/a" while it cannot be read.
pub(crate) fn or_na(text: Option<String>) -> String {
    text.unwrap_or_else(|| "n/a".into())
}

/// "25% (2.0/8.0 GiB)".
pub(crate) fn memory_text(memory: MemoryUsage) -> String {
    let gib = |kib: u64| kib as f64 / 1_048_576.0;
    let percent = match memory.total_kib {
        0 => 0.0,
        total => 100.0 * memory.used_kib as f64 / total as f64,
    };
    format!(
        "{percent:.0}% ({:.1}/{:.1} GiB)",
        gib(memory.used_kib),
        gib(memory.total_kib)
    )
}

/// The GNSS page's values, empty where the receiver has given none: the
/// receiver, its status, satellites, position, altitude, speed, HDOP and
/// time.
pub(crate) fn gnss_rows(gnss: &GnssSnapshot) -> [String; 8] {
    let text = |value: Option<String>| value.unwrap_or_default();
    [
        text(gnss.receiver.clone()),
        gnss_status(gnss.status).into(),
        text(
            gnss.satellites
                .map(|s| format!("{} / {}", s.used, s.visible)),
        ),
        text(
            gnss.position
                .map(|p| format!("{:.5}, {:.5}", p.latitude, p.longitude)),
        ),
        text(gnss.altitude_m.map(|m| format!("{m:.1} m"))),
        text(gnss.speed_kmh.map(|kmh| format!("{kmh:.1} km/h"))),
        text(gnss.hdop.map(|hdop| format!("{hdop:.1}"))),
        // "2026-09-20T12:00:00.000Z" as "2026-09-20 12:00:00.000".
        text(
            gnss.utc
                .as_ref()
                .map(|time| time.replace('T', " ").replace('Z', "")),
        ),
    ]
}

/// The GNSS page's Status / Fix.
pub(crate) fn gnss_status(status: GnssStatus) -> &'static str {
    match status {
        GnssStatus::Connecting => "Connecting to GPSD",
        GnssStatus::Unavailable => "GPSD unavailable",
        GnssStatus::NotDetected => "Not detected",
        GnssStatus::Waiting => "Detected / waiting for data",
        GnssStatus::Stale => "Detected / data stale",
        GnssStatus::NoFix => "Connected / No fix",
        GnssStatus::Fix2d => "Connected / 2D fix",
        GnssStatus::Fix3d => "Connected / 3D fix",
    }
}

/// What the reverse page says while it has no picture to show: only that
/// there is no camera it can use, which the core's log explains; nothing
/// while one starts.
pub(crate) fn camera_text(camera: Option<&CameraState>) -> &'static str {
    match camera {
        Some(CameraState::Missing | CameraState::Failed(_)) => "No camera connected",
        Some(CameraState::Ready { .. } | CameraState::Showing { .. }) | None => "",
    }
}

/// With wireless mode on, the Phone page offers pairing a phone.
pub(crate) fn pair_option(state: &UiState) -> bool {
    state.core_connected && state.snapshot.wireless.enabled
}

/// The Phone page's message until a phone connects. With the hotspot on,
/// paired phones are called, or the default one, except while pairing is open:
/// then, how to pair; and none once Settings disconnected the phone.
pub(crate) fn phone_message(state: &UiState) -> String {
    let bluetooth = &state.snapshot.bluetooth;
    if !pair_option(state) {
        return "Waiting for phone".into();
    }
    if bluetooth.paused && !bluetooth.pairing {
        return "Disconnected\nConnect in Settings calls the phone again".into();
    }
    if !bluetooth.pairing {
        return default_phone(state).map_or("Waiting for paired phone".into(), |name| {
            format!("Waiting for {name}")
        });
    }
    let name = if bluetooth.name.is_empty() {
        "NavBridge"
    } else {
        &bluetooth.name
    };
    // Until the core's snapshot confirms it, the time left is not known yet.
    match bluetooth.pairing_seconds {
        0 => format!("On your phone, pair with {name}"),
        left => format!(
            "On your phone, pair with {name}\n{}:{:02} left",
            left / 60,
            left % 60
        ),
    }
}

/// The menu's status lights: Bluetooth ready for phones, the hotspot up, and a
/// GNSS fix, orange while a receiver has none.
pub(crate) fn status_lights(snapshot: &AppSnapshot) -> (LedState, LedState, LedState) {
    let light = |on: bool| if on { LedState::On } else { LedState::Off };
    let gnss = if snapshot.gnss.position.is_some() {
        LedState::On
    } else if snapshot.gnss.receiver.is_some() {
        LedState::Waiting
    } else {
        LedState::Off
    };
    (
        light(snapshot.bluetooth.ready),
        light(snapshot.wireless.hotspot),
        gnss,
    )
}

/// The menu's time: the local time while the Pi's clock is synchronized, and
/// none until then, as it may be wrong.
pub(crate) fn menu_clock() -> String {
    if navbridge_common::clock_synced() {
        clock_text()
    } else {
        String::new()
    }
}

/// Local time, "14:05".
pub(crate) fn clock_text() -> String {
    let local = navbridge_common::local_time();
    format!("{:02}:{:02}", local.tm_hour, local.tm_min)
}

/// "123 456", as phones show pairing codes.
pub(crate) fn spaced(code: &str) -> String {
    match (code.get(..3), code.get(3..)) {
        (Some(head), Some(tail)) if code.len() == 6 => format!("{head} {tail}"),
        _ => code.into(),
    }
}

/// A reading the core reports, which is unavailable while it is not connected.
pub(crate) fn core_value(connected: bool, value: &str) -> String {
    if connected {
        available(value)
    } else {
        "Unavailable".into()
    }
}

/// The I-Bus link, with how many frames it carried.
pub(crate) fn vehicle_status(vehicle: &VehicleSnapshot, core_connected: bool) -> String {
    let status = core_value(core_connected, &vehicle.status);
    match (core_connected, vehicle.frames, vehicle.bad_lines) {
        (false, ..) | (true, 0, 0) => status,
        (true, frames, 0) => format!("{status} · {frames} frames"),
        (true, frames, bad) => format!("{status} · {frames} frames, {bad} damaged"),
    }
}

/// "120 km/h", or "n/a" until the car has said.
pub(crate) fn reading(value: Option<impl std::fmt::Display>, unit: &str) -> String {
    value.map_or_else(|| "n/a".into(), |value| format!("{value} {unit}"))
}

/// The GNSS speed beside the car's own, while there is a fix.
pub(crate) fn gnss_speed(speed_kmh: Option<f64>) -> String {
    speed_kmh.map_or_else(String::new, |kmh| format!("GPS {kmh:.1} km/h"))
}

/// "1 024 km".
pub(crate) fn kilometres(km: Option<u16>) -> String {
    let Some(km) = km else {
        return "n/a".into();
    };
    let digits = km.to_string();
    let mut grouped = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            grouped.push(' ');
        }
        grouped.push(digit);
    }
    format!("{grouped} km")
}

/// Tenths of a litre per 100 km, as "13.2 L/100 km".
pub(crate) fn consumption(dl: Option<u16>) -> String {
    match dl {
        Some(dl) => format!("{}.{} L/100 km", dl / 10, dl % 10),
        None => "n/a".into(),
    }
}

/// An Audio row pair: stereo or mono, and the sampling rate, while the stream
/// runs; "Idle" otherwise.
pub(crate) fn stream_text(
    format: Option<StreamFormat>,
    codec_present: bool,
    core_connected: bool,
) -> (String, String) {
    let both = |text: &str| (text.to_string(), text.to_string());
    match format {
        _ if !core_connected => both("Unavailable"),
        _ if !codec_present => both("n/a"),
        None => both("Idle"),
        Some(format) => (
            match format.channels {
                1 => "Mono".into(),
                2 => "Stereo".into(),
                channels => format!("{channels} channels"),
            },
            format!("{} kHz", f64::from(format.rate) / 1000.0),
        ),
    }
}

/// The projection resolution row. CarPlay is not part of this build, so only
/// Android Auto has a resolution.
pub(crate) fn projection_resolution(video: Option<VideoSettings>) -> String {
    match video {
        Some(v) => format!("AA {}x{} · CarPlay n/a", v.width, v.height),
        None => "Unavailable".into(),
    }
}

/// System's USB Devices: the plugged-in devices' names, in the order of their
/// ports, then Empty for the rest of the rows; Unavailable without the core.
pub(crate) fn usb_rows(snapshot: &AppSnapshot, core_connected: bool) -> Vec<String> {
    let devices = &snapshot.system.usb_devices;
    (0..USB_ROWS)
        .map(|row| match devices.get(row) {
            _ if !core_connected => "Unavailable".into(),
            Some(name) => name.clone(),
            None => "Empty".into(),
        })
        .collect()
}
