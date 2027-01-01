//! Forward display input to the active phone.

use crate::input::KeyAction;
use crate::menu::{Menu, Outcome};
use crate::state::{Commands, UiState};
use navbridge_common::{AppSnapshot, AspectRatio, ClientCommand, NavigationKey, TouchKind};

pub(crate) fn navigation_key(action: KeyAction) -> Option<NavigationKey> {
    match action {
        KeyAction::Up => Some(NavigationKey::Up),
        KeyAction::Down => Some(NavigationKey::Down),
        KeyAction::Left => Some(NavigationKey::Left),
        KeyAction::Right => Some(NavigationKey::Right),
        KeyAction::Select => Some(NavigationKey::Select),
        KeyAction::Back => Some(NavigationKey::Back),
        _ => None,
    }
}

pub(crate) fn core_hello(state: &mut UiState, aspect_ratio: AspectRatio, commands: &Commands) {
    state.set_aspect_ratio(aspect_ratio);
    let (width, height) = state.frame_size;
    let _ = commands.send(ClientCommand::SetFrameSize { width, height });
}

/// The menu chose a shape: the UI takes it at once and says its new size,
/// which starts the phone's session again in it. A key or a finger the phone
/// still holds is let go first.
pub(crate) fn core_aspect_ratio(
    state: &mut UiState,
    aspect_ratio: AspectRatio,
    commands: &Commands,
) {
    release_navigation(state, commands);
    core_hello(state, aspect_ratio, commands);
}

/// Releases a key or a finger the phone still holds.
pub(crate) fn release_navigation(state: &mut UiState, commands: &Commands) {
    if let Some(key) = state.held_navigation.take() {
        let _ = commands.send(ClientCommand::NavigationInput {
            key,
            pressed: false,
        });
    }
    if let Some((x, y)) = state.touch.take() {
        let _ = commands.send(ClientCommand::Touch {
            kind: TouchKind::Up,
            x,
            y,
        });
    }
}

/// Release any held input before the reverse view takes over.
pub(crate) fn apply_snapshot(state: &mut UiState, snapshot: AppSnapshot, commands: &Commands) {
    state
        .menu
        .refresh_phones(&state.snapshot.phones, &snapshot.phones);
    state.snapshot = snapshot;
    if !state.snapshot.projection.phone_connected {
        state.clear_projection();
    } else if state.reversing() {
        release_navigation(state, commands);
    }
    // Once the phone's picture has taken the screen, the splash is next.
    if state.show_projection() {
        state.menu = Menu::default();
    }
    state.refresh_web_page();
}

pub(crate) fn handle_key_event(
    state: &mut UiState,
    action: KeyAction,
    pressed: bool,
    repeat: bool,
    commands: &Commands,
) {
    if !pressed {
        if state.held_navigation.is_some() && state.held_navigation == navigation_key(action) {
            release_navigation(state, commands);
        }
        return;
    }
    if repeat {
        return;
    }
    let command = match action {
        KeyAction::NightMode(enabled) => ClientCommand::SetNightMode { enabled },
        KeyAction::ParkingBrake(engaged) => ClientCommand::SetParkingBrake { engaged },
        KeyAction::Quit => {
            release_navigation(state, commands);
            let _ = slint::quit_event_loop();
            return;
        }
        // Any button gives the screen back to what the settings page's code
        // covers.
        _ if state.show_web_code() && state.web_code_covers() => {
            state.web_hidden = true;
            return;
        }
        // The menu, or the splash with its button, takes the keys the phone's
        // picture would.
        _ if state.menu_has_keys() && navigation_key(action).is_some() => {
            match state.menu.press(action, &state.snapshot.phones) {
                Some(Outcome::Command(command)) => command,
                Some(Outcome::Projection) => {
                    state.host_ui = false;
                    ClientCommand::ResumeProjection
                }
                None => return,
            }
        }
        _ if !state.core_connected
            || !state.snapshot.projection.phone_connected
            || state.reversing() =>
        {
            return
        }
        KeyAction::Phone(action) => {
            release_navigation(state, commands);
            ClientCommand::PhoneAction { action }
        }
        _ => {
            let Some(key) = navigation_key(action) else {
                return;
            };
            release_navigation(state, commands);
            state.held_navigation = Some(key);
            ClientCommand::NavigationInput { key, pressed: true }
        }
    };
    let _ = commands.send(command);
}
