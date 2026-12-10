use std::sync::mpsc::{self, Receiver};

use crate::actions::handle_key_event;
use crate::input::KeyAction;
use crate::menu::{Menu, Page};
use crate::state::*;
use navbridge_common::{Changer, ClientCommand, MenuChoice, PhonesSnapshot, ReverseView};

fn real_changer() -> UiState {
    let mut state = UiState {
        core_connected: true,
        ..UiState::default()
    };
    state.snapshot.vehicle.changer = Some(Changer::Real);
    state.snapshot.phones = PhonesSnapshot {
        paired: vec!["Pixel 10".into(), "iPhone".into()],
        pairing_left: None,
        wireless: true,
        password: Some("secret12".into()),
    };
    state
}

/// Presses each key, and the commands that went out.
fn press(state: &mut UiState, keys: &[KeyAction]) -> Vec<ClientCommand> {
    let (tx, rx): (_, Receiver<ClientCommand>) = mpsc::channel();
    for key in keys {
        handle_key_event(state, *key, true, false, &tx);
        handle_key_event(state, *key, false, false, &tx);
    }
    rx.try_iter().collect()
}

fn labels(state: &UiState) -> Vec<(String, String)> {
    state.menu.view(&state.snapshot.phones).items
}

#[test]
fn the_menu_stands_in_for_the_splash_only_with_a_real_cd_changer() {
    let mut state = real_changer();
    assert!(state.show_menu());
    for changer in [
        None,
        Some(Changer::Off),
        Some(Changer::Waiting),
        Some(Changer::Emulated),
    ] {
        state.snapshot.vehicle.changer = changer;
        assert!(!state.show_menu());
        assert!(press(&mut state, &[KeyAction::Select]).is_empty());
    }
    state.snapshot.vehicle.changer = Some(Changer::Real);
    state.snapshot.vehicle.reverse = Some(true);
    state.snapshot.reverse_view = ReverseView::Pdc;
    assert!(!state.show_menu());
    state.snapshot.vehicle.reverse = Some(false);
    state.snapshot.projection.phone_connected = true;
    state.snapshot.projection.streaming = true;
    assert!(!state.show_menu());
    state.disconnect_projection();
    assert!(!state.show_menu());
}

#[test]
fn the_knob_walks_the_tiles_and_up_and_down_change_row() {
    let mut state = real_changer();
    let view = state.menu.view(&state.snapshot.phones);
    assert!(view.grid);
    assert_eq!(
        view.items
            .iter()
            .map(|(label, _)| label.as_str())
            .collect::<Vec<_>>(),
        ["AA - CarPlay", "Wireless", "Pair phone", "Paired phones"]
    );
    let mut seen = Vec::new();
    for _ in 0..4 {
        press(&mut state, &[KeyAction::Right]);
        seen.push(state.menu.selected);
    }
    assert_eq!(seen, [1, 2, 3, 0]);
    press(&mut state, &[KeyAction::Left]);
    assert_eq!(state.menu.selected, 3);
    press(&mut state, &[KeyAction::Up]);
    assert_eq!(state.menu.selected, 1);
    press(&mut state, &[KeyAction::Down]);
    assert_eq!(state.menu.selected, 3);
    // Back stays on the home page.
    press(&mut state, &[KeyAction::Back]);
    assert_eq!(state.menu.page, Page::Home);
}

#[test]
fn wireless_turns_on_and_off_and_shows_its_password_when_asked() {
    let mut state = real_changer();
    assert!(press(&mut state, &[KeyAction::Right, KeyAction::Select]).is_empty());
    assert_eq!(state.menu.page, Page::Wireless);
    let row = |state: &UiState, i: usize| labels(state)[i].clone();
    assert_eq!(row(&state, 0), ("Enable".into(), "On".into()));
    assert_eq!(row(&state, 1), ("Password".into(), "****".into()));
    assert_eq!(row(&state, 2), ("Back".into(), String::new()));
    assert!(matches!(
        press(&mut state, &[KeyAction::Select]).as_slice(),
        [ClientCommand::Choose {
            choice: MenuChoice::Wireless(false)
        }]
    ));
    press(&mut state, &[KeyAction::Right, KeyAction::Select]);
    assert_eq!(row(&state, 1).1, "secret12");
    press(&mut state, &[KeyAction::Select]);
    assert_eq!(row(&state, 1).1, "****");
    // Shown, then hidden again on leaving.
    press(
        &mut state,
        &[KeyAction::Select, KeyAction::Right, KeyAction::Select],
    );
    assert_eq!(
        state.menu,
        Menu {
            page: Page::Home,
            selected: 1,
            password_shown: false
        }
    );
    // Before wireless mode was ever on, there is none to show.
    state.snapshot.phones.password = None;
    press(
        &mut state,
        &[KeyAction::Select, KeyAction::Right, KeyAction::Select],
    );
    assert_eq!(row(&state, 1).1, "--");
    press(&mut state, &[KeyAction::Back]);
    assert_eq!(state.menu.page, Page::Home);
}

#[test]
fn pair_phone_opens_pairing_and_closes_it_while_open() {
    let mut state = real_changer();
    assert!(matches!(
        press(
            &mut state,
            &[KeyAction::Right, KeyAction::Right, KeyAction::Select]
        )
        .as_slice(),
        [ClientCommand::Choose {
            choice: MenuChoice::Pairing(true)
        }]
    ));
    state.snapshot.phones.pairing_left = Some(118);
    assert_eq!(labels(&state)[2], ("Pair phone".into(), "118 s".into()));
    assert!(matches!(
        press(&mut state, &[KeyAction::Select]).as_slice(),
        [ClientCommand::Choose {
            choice: MenuChoice::Pairing(false)
        }]
    ));
}

#[test]
fn a_paired_phone_is_disconnected_or_forgotten_from_its_page() {
    let mut state = real_changer();
    assert!(matches!(
        press(&mut state, &[KeyAction::Left, KeyAction::Select]).as_slice(),
        [ClientCommand::ListPhones]
    ));
    assert_eq!(state.menu.page, Page::Phones);
    let names: Vec<_> = labels(&state).into_iter().map(|(label, _)| label).collect();
    assert_eq!(names, ["Pixel 10", "iPhone", "--", "--", "Back"]);
    // A place with no phone does nothing.
    assert!(press(
        &mut state,
        &[KeyAction::Down, KeyAction::Down, KeyAction::Select]
    )
    .is_empty());
    assert_eq!(state.menu.page, Page::Phones);
    press(&mut state, &[KeyAction::Up, KeyAction::Select]);
    assert_eq!(state.menu.page, Page::Phone(1));
    assert_eq!(state.menu.view(&state.snapshot.phones).title, "iPhone");
    assert!(matches!(
        press(&mut state, &[KeyAction::Right, KeyAction::Select]).as_slice(),
        [ClientCommand::Choose {
            choice: MenuChoice::Forget(1)
        }]
    ));
    assert_eq!((state.menu.page, state.menu.selected), (Page::Phones, 1));
    assert!(matches!(
        press(
            &mut state,
            &[KeyAction::Up, KeyAction::Select, KeyAction::Select]
        )
        .as_slice(),
        [ClientCommand::Choose {
            choice: MenuChoice::Disconnect(0)
        }]
    ));
    // Back, from the phone's page, then the list's.
    press(&mut state, &[KeyAction::Select, KeyAction::Back]);
    assert_eq!(state.menu.page, Page::Phones);
    press(&mut state, &[KeyAction::Left, KeyAction::Select]);
    assert_eq!((state.menu.page, state.menu.selected), (Page::Home, 3));
}

#[test]
fn the_phones_exit_shows_the_menu_until_aa_carplay_is_chosen() {
    let mut state = real_changer();
    state.snapshot.projection.phone_connected = true;
    state.snapshot.projection.streaming = true;
    // While the phone's picture shows, the keys are the phone's.
    assert!(matches!(
        press(&mut state, &[KeyAction::Right]).as_slice(),
        [
            ClientCommand::NavigationInput { pressed: true, .. },
            ClientCommand::NavigationInput { pressed: false, .. }
        ]
    ));
    state.host_ui = true;
    assert!(state.show_menu() && !state.show_projection());
    assert!(press(&mut state, &[KeyAction::Right]).is_empty());
    assert!(matches!(
        press(&mut state, &[KeyAction::Left, KeyAction::Select]).as_slice(),
        [ClientCommand::ResumeProjection]
    ));
    assert!(!state.host_ui && state.show_projection());
}
