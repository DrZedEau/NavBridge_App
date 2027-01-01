mod actions;
mod config;
mod frame_watch;
mod input;
mod menu;
mod pdc;
mod projection;
mod render;
mod state;
#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::env;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;

use crate::actions::{
    apply_snapshot, core_aspect_ratio, core_hello, handle_key_event, release_navigation,
};
use crate::config::{KeyboardConfig, UiConfig};
use crate::input::{KeyAction, KeyMap};
use crate::menu::Menu;
use crate::projection::{refresh_camera, refresh_projection, touch_projection};
use crate::render::render_state;
use crate::state::UiState;
use navbridge_common::ipc_client::{self, IpcEvent};
use navbridge_common::{
    camera_frame_path, video_frame_path, ProjectionEvent, ServerEvent, MEDIA_HEIGHT, MEDIA_WIDTH,
    UI_HEIGHT, UI_WIDTH,
};
use slint::Image;
use tracing_subscriber::EnvFilter;

slint::include_modules!();

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .compact()
        .init();

    if let Err(err) = run() {
        eprintln!("navbridge-ui: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let (ui_config_path, keyboard_path, settings_path) = parse_args()?;
    let ui_config = UiConfig::load(&ui_config_path)?;
    let keyboard_config = KeyboardConfig::load(&keyboard_path)?;
    let keymap = Rc::new(KeyMap::new(&keyboard_config)?);

    // Twice as large: the same layout drawn at twice the panel's size. The
    // window reads this as it opens, before any other thread runs.
    if ui_config.scale > 1 {
        env::set_var("SLINT_SCALE_FACTOR", ui_config.scale.to_string());
    }
    // The wide layout, until the core says which settings.toml has.
    let frame_size = (UI_WIDTH * ui_config.scale, UI_HEIGHT * ui_config.scale);

    let ui = AppWindow::new()?;
    ui.window().set_fullscreen(ui_config.fullscreen);
    // Another car's drawing for the PDC's page, whichever car Settings has;
    // that car's if it cannot be read.
    if let Some(path) = &ui_config.pdc_car {
        match Image::load_from_path(path) {
            Ok(car) => {
                ui.set_pdc_car(car);
                ui.set_pdc_car_loaded(true);
            }
            Err(e) => {
                tracing::warn!(path = %path.display(), ?e, "cannot read pdc_car; drawing the chosen car")
            }
        }
    }

    let frame_path = video_frame_path(&ui_config.socket_path);
    let camera_path = camera_frame_path(&ui_config.socket_path);
    let mut state = UiState {
        frame_size,
        frame_path: frame_path.clone(),
        camera_path: camera_path.clone(),
        ..UiState::default()
    };
    // The boot splash's colours, until the core says them.
    if let Some(path) = &settings_path {
        state.snapshot.theme = navbridge_common::Theme::saved(path);
    }
    let state = Rc::new(RefCell::new(state));
    render_state(&ui, &state.borrow());

    let weak = ui.as_weak();
    let (command_tx, event_rx) = ipc_client::spawn(
        "navbridge-ui",
        ui_config.socket_path.clone(),
        ui_config.reconnect_ms,
        move || {
            let _ = weak.upgrade_in_event_loop(|ui| ui.invoke_core_message());
        },
    );

    {
        let state = Rc::clone(&state);
        let keymap = Rc::clone(&keymap);
        let command_tx = command_tx.clone();
        let weak = ui.as_weak();
        ui.on_key_event(move |text, pressed, repeat| {
            let text = text.to_string();
            let Some(action) = keymap.action_for(&text) else {
                return;
            };

            // The keyboard acts alongside the car's buttons: the board types
            // no keys for them, so none acts twice.
            let mut state = state.borrow_mut();
            let code = state.show_web_code();
            let menu = state.menu_has_keys();
            handle_key_event(&mut state, action, pressed, repeat, &command_tx);
            // The menu opens, moves and closes at once, not at the core's next
            // message, and the settings page's code goes.
            let changed = menu || state.show_web_code() != code;
            if let Some(ui) = weak.upgrade().filter(|_| changed) {
                render_state(&ui, &state);
            }
        });
    }

    // A tap on the menu, or on the button that opens it, selects as the
    // knob's press would.
    {
        let state = Rc::clone(&state);
        let commands = command_tx.clone();
        let weak = ui.as_weak();
        ui.on_menu_tap(move |index| {
            let mut state = state.borrow_mut();
            state.menu.selected = index as usize;
            handle_key_event(&mut state, KeyAction::Select, true, false, &commands);
            if let Some(ui) = weak.upgrade() {
                render_state(&ui, &state);
            }
        });
    }

    // A tap on the settings page's code, as any button.
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_web_tap(move || {
            let mut state = state.borrow_mut();
            state.web_hidden = true;
            if let Some(ui) = weak.upgrade() {
                render_state(&ui, &state);
            }
        });
    }

    // Touches on the projection go to the phone; the window stays as it is.
    {
        let state = Rc::clone(&state);
        let commands = command_tx.clone();
        ui.on_projection_touch(move |kind, x, y| {
            touch_projection(&mut state.borrow_mut(), kind, x, y, &commands);
        });
    }

    // IPC runs on a worker thread, which wakes this handler for each message
    // from the core to apply it on Slint's main/UI thread.
    {
        let state = Rc::clone(&state);
        let commands = command_tx.clone();
        let weak = ui.as_weak();
        ui.on_core_message(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let mut changed = false;
            let mut state = state.borrow_mut();
            while let Ok(event) = event_rx.try_recv() {
                changed = true;
                match event {
                    IpcEvent::Connected => state.core_connected = true,
                    IpcEvent::Disconnected(reason) => {
                        tracing::debug!(%reason, "core offline");
                        state.disconnect_projection();
                    }
                    IpcEvent::Server(ServerEvent::Hello {
                        ui_width,
                        ui_height,
                        media_width,
                        media_height,
                        media_dpi,
                        aspect_ratio,
                        ..
                    }) => {
                        // Reject an incompatible backend early: whatever panel this
                        // UI has, the core names the same sizes, and media stays
                        // 800x480 with configurable density.
                        if (ui_width, ui_height) != (UI_WIDTH, UI_HEIGHT)
                            || (media_width, media_height) != (MEDIA_WIDTH, MEDIA_HEIGHT)
                            || media_dpi == 0
                        {
                            tracing::warn!("core media geometry mismatch");
                            state.core_connected = false;
                        } else {
                            core_hello(&mut state, aspect_ratio, &commands);
                        }
                    }
                    IpcEvent::Server(ServerEvent::AspectRatio { aspect_ratio }) => {
                        core_aspect_ratio(&mut state, aspect_ratio, &commands);
                    }
                    IpcEvent::Server(ServerEvent::Snapshot { snapshot }) => {
                        apply_snapshot(&mut state, *snapshot, &commands);
                    }
                    IpcEvent::Server(ServerEvent::ProjectionEvent { event }) => match event {
                        ProjectionEvent::PhoneConnected => {
                            state.snapshot.projection.phone_connected = true
                        }
                        // A phone starting anew takes the screen from the menu.
                        ProjectionEvent::StreamingReady => {
                            state.snapshot.projection.streaming = true;
                            state.host_ui = false;
                        }
                        ProjectionEvent::PhoneDisconnected => {
                            state.snapshot.projection.phone_connected = false;
                            state.snapshot.projection.streaming = false;
                            state.clear_projection();
                        }
                        // With a real CD changer, the menu's home page.
                        ProjectionEvent::RequestHostUi if state.own_menu() => {
                            release_navigation(&mut state, &commands);
                            state.host_ui = true;
                            state.menu = Menu::opened();
                        }
                        // Otherwise there is no host menu here: the core shows the
                        // factory navigation, and the phone gets video focus back.
                        ProjectionEvent::RequestHostUi => {
                            let _ =
                                commands.send(navbridge_common::ClientCommand::ResumeProjection);
                        }
                    },
                    // For the settings page alone.
                    IpcEvent::Server(ServerEvent::Settings { .. }) => {}
                    // A car button, as its key would act.
                    IpcEvent::Server(ServerEvent::Input { action, pressed }) => {
                        handle_key_event(&mut state, action.into(), pressed, false, &commands)
                    }
                }
            }
            if changed {
                render_state(&ui, &state);
            }
        });
    }

    // Projection frames are exchanged out-of-band through tmpfs. The USB/backend
    // session remains 800x480; FFmpeg publishes an RGBA view at the panel's exact
    // size for Slint so video never travels through the JSON control socket. Each frame
    // is loaded as soon as the core publishes it; LinuxKMS shows it at the
    // next vblank.
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        let frame_stats = env::var_os("NAVBRIDGE_FRAME_STATS").is_some();
        let mut sample_start = Instant::now();
        let mut sample_frames = 0u64;
        ui.on_frame_ready(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            if !refresh_projection(&ui, &state.borrow()) || !frame_stats {
                return;
            }
            sample_frames += 1;
            let seconds = sample_start.elapsed().as_secs_f64();
            if seconds >= 5.0 {
                tracing::info!(
                    fps = sample_frames as f64 / seconds,
                    frames = sample_frames,
                    seconds,
                    "projection UI frame updates"
                );
                sample_start = Instant::now();
                sample_frames = 0;
            }
        });
    }
    let weak = ui.as_weak();
    frame_watch::spawn(&frame_path, move || {
        let _ = weak.upgrade_in_event_loop(|ui| ui.invoke_frame_ready());
    })?;
    // The reverse camera's frames, beside them, the same way.
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_camera_ready(move || {
            if let Some(ui) = weak.upgrade() {
                refresh_camera(&ui, &state.borrow());
            }
        });
    }
    let weak = ui.as_weak();
    frame_watch::spawn(&camera_path, move || {
        let _ = weak.upgrade_in_event_loop(|ui| ui.invoke_camera_ready());
    })?;

    ui.run()?;
    Ok(())
}

/// The paths of frontend.toml, keyboard.toml and, if given, settings.toml.
fn parse_args() -> Result<(PathBuf, PathBuf, Option<PathBuf>), Box<dyn std::error::Error>> {
    let mut ui = PathBuf::from("config/frontend.toml");
    let mut keyboard = PathBuf::from("config/keyboard.toml");
    let mut settings = None;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => ui = PathBuf::from(args.next().ok_or("--config needs a path")?),
            "--keyboard" => keyboard = PathBuf::from(args.next().ok_or("--keyboard needs a path")?),
            "--settings" => settings = Some(args.next().ok_or("--settings needs a path")?.into()),
            "-h" | "--help" => {
                println!(
                    "NavBridge UI\n\nUsage: navbridge-ui [--config PATH] [--keyboard PATH] [--settings PATH]\n\n--settings: settings.toml, for its theme until the core runs\n\nUI: 400x240, or 320x240 by settings.toml's aspect_ratio; media session: 800x480; DPI from settings.toml's ui_size"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}").into()),
        }
    }
    Ok((ui, keyboard, settings))
}
