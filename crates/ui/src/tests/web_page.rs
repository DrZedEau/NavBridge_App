use std::sync::mpsc;

use crate::actions::{apply_snapshot, handle_key_event};
use crate::input::KeyAction;
use crate::render::{idle_text, qr_code};
use crate::state::*;
use navbridge_common::{AppSnapshot, Changer, ReverseView, WebPage};

fn page() -> Option<WebPage> {
    Some(WebPage {
        address: "http://192.168.44.2".into(),
        opened: false,
    })
}

/// A UI that got this snapshot from the core.
fn with(snapshot: &AppSnapshot) -> UiState {
    let mut state = UiState {
        core_connected: true,
        ..UiState::default()
    };
    take(&mut state, snapshot);
    state
}

fn take(state: &mut UiState, snapshot: &AppSnapshot) {
    apply_snapshot(state, snapshot.clone(), &mpsc::channel().0);
}

fn projecting() -> AppSnapshot {
    let mut snapshot = AppSnapshot {
        web_page: page(),
        ..AppSnapshot::default()
    };
    snapshot.projection.phone_connected = true;
    snapshot.projection.streaming = true;
    snapshot
}

/// With the splash's button, and the menu that it opens.
fn with_menu() -> AppSnapshot {
    let mut snapshot = AppSnapshot {
        web_page: page(),
        ..AppSnapshot::default()
    };
    snapshot.vehicle.changer = Some(Changer::Real);
    snapshot
}

#[test]
fn the_code_shows_until_the_phone_has_opened_the_page() {
    for mut snapshot in [AppSnapshot::default(), projecting(), with_menu()] {
        snapshot.web_page = None;
        let mut state = with(&snapshot);
        assert!(!state.show_web_code());
        snapshot.web_page = page();
        take(&mut state, &snapshot);
        assert!(state.show_web_code());
        snapshot.web_page.as_mut().unwrap().opened = true;
        take(&mut state, &snapshot);
        assert!(!state.show_web_code());
    }
}

#[test]
fn the_splash_keeps_the_code_whatever_button_is_pressed() {
    let snapshot = AppSnapshot {
        web_page: page(),
        ..AppSnapshot::default()
    };
    let mut state = with(&snapshot);
    handle_key_event(
        &mut state,
        KeyAction::Select,
        true,
        false,
        &mpsc::channel().0,
    );
    assert!(state.show_web_code());
}

#[test]
fn over_a_phones_picture_the_code_goes_with_any_button_which_does_nothing_else() {
    let (tx, rx) = mpsc::channel();
    let mut snapshot = projecting();
    let mut state = with(&snapshot);
    assert!(state.show_web_code());
    handle_key_event(&mut state, KeyAction::Select, true, false, &tx);
    handle_key_event(&mut state, KeyAction::Select, false, false, &tx);
    assert!(!state.show_web_code());
    assert!(rx.try_recv().is_err());
    // It stays away, and the next button is the phone's.
    take(&mut state, &snapshot);
    assert!(!state.show_web_code());
    handle_key_event(&mut state, KeyAction::Select, true, false, &tx);
    assert!(rx.try_recv().is_ok());
    // Until a phone shares its connection again, at the same address or not.
    snapshot.web_page = None;
    take(&mut state, &snapshot);
    snapshot.web_page = page();
    take(&mut state, &snapshot);
    assert!(state.show_web_code());
}

#[test]
fn a_button_sends_the_code_away_before_it_opens_the_menu() {
    let (tx, rx) = mpsc::channel();
    let mut state = with(&with_menu());
    assert!(state.show_web_code() && state.show_connections());
    handle_key_event(&mut state, KeyAction::Select, true, false, &tx);
    assert!(!state.show_web_code() && !state.show_menu());
    handle_key_event(&mut state, KeyAction::Select, true, false, &tx);
    assert!(state.show_menu());
    assert!(rx.try_recv().is_err());
}

#[test]
fn on_the_road_the_phones_picture_and_the_menu_come_back_for_good() {
    for mut snapshot in [projecting(), with_menu()] {
        let mut state = with(&snapshot);
        assert!(state.show_web_code());
        snapshot.vehicle.speed_kmh = Some(30);
        take(&mut state, &snapshot);
        assert!(!state.show_web_code());
        snapshot.vehicle.speed_kmh = Some(0);
        take(&mut state, &snapshot);
        assert!(!state.show_web_code(), "not at each stop");
    }
}

#[test]
fn the_code_never_covers_the_reverse_view() {
    let mut snapshot = projecting();
    snapshot.vehicle.reverse = Some(true);
    snapshot.reverse_view = ReverseView::Pdc;
    let mut state = with(&snapshot);
    assert!(!state.show_web_code());
    snapshot.vehicle.reverse = Some(false);
    take(&mut state, &snapshot);
    assert!(state.show_web_code());
}

#[test]
fn an_update_shows_in_place_of_the_phones_picture_and_the_menu() {
    for mut snapshot in [projecting(), with_menu()] {
        let (tx, rx) = mpsc::channel();
        snapshot.web_page = None;
        snapshot.updating = Some("Updating".into());
        let mut state = with(&snapshot);
        assert!(!state.show_projection() && !state.menu_has_keys());
        assert_eq!(idle_text(&state), "Updating");
        // The menu, unseen, takes no button.
        let menu = state.menu.clone();
        snapshot.projection.phone_connected = false;
        take(&mut state, &snapshot);
        handle_key_event(&mut state, KeyAction::Select, true, false, &tx);
        assert_eq!(state.menu, menu);
        assert!(rx.try_recv().is_err());
        // The reverse view stays what the car needs most.
        snapshot.vehicle.reverse = Some(true);
        snapshot.reverse_view = ReverseView::Pdc;
        take(&mut state, &snapshot);
        assert!(state.reversing());
    }
}

#[test]
fn the_qr_code_of_the_longest_address_leaves_whole_pixels_for_each_module() {
    let code = qr_code("http://192.168.144.255").unwrap();
    let size = code.size();
    assert_eq!(size.width, size.height);
    // On the 4:3 panel, the narrowest: 5 pixels for each.
    assert!(168 / size.width >= 5, "{size:?}");
}
