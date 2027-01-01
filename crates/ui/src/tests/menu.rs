use std::sync::mpsc::{self, Receiver};

use crate::actions::{apply_snapshot, handle_key_event};
use crate::input::KeyAction;
use crate::menu::{Menu, Page};
use crate::render::idle_text;
use crate::state::*;
use navbridge_common::{
    Changer, ClientCommand, MenuChoice, PairedPhone, PhoneId, PhonesSnapshot, ReverseView,
};

/// With the menu open.
fn real_changer() -> UiState {
    let mut state = UiState {
        core_connected: true,
        menu: Menu::opened(),
        ..UiState::default()
    };
    state.snapshot.vehicle.changer = Some(Changer::Real);
    state.snapshot.phones = PhonesSnapshot {
        paired: vec![
            PairedPhone {
                id: PhoneId("pixel".into()),
                name: "Pixel 10".into(),
            },
            PairedPhone {
                id: PhoneId("apple".into()),
                name: "iPhone".into(),
            },
        ],
        pairing_left: None,
        wireless: true,
        password: Some("secret12".into()),
        preferred: None,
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

/// From the first tile, to the list of paired phones.
fn open_phones(state: &mut UiState) {
    press(
        state,
        &[KeyAction::Right, KeyAction::Right, KeyAction::Select],
    );
    assert_eq!(state.menu.page, Page::Phones);
}

fn labels(state: &UiState) -> Vec<(String, String)> {
    state.menu.view(&state.snapshot.phones).items
}

#[test]
fn the_splash_shows_first_and_its_button_opens_the_menu() {
    let mut state = real_changer();
    state.menu = Menu::default();
    assert!(state.show_connections() && !state.show_menu());
    assert_eq!(idle_text(&state), "Waiting for a phone");
    // Only a press of the knob opens it, at its first tile.
    let others = [
        KeyAction::Left,
        KeyAction::Right,
        KeyAction::Up,
        KeyAction::Down,
        KeyAction::Back,
    ];
    assert!(press(&mut state, &others).is_empty());
    assert!(state.show_connections());
    assert!(press(&mut state, &[KeyAction::Select]).is_empty());
    assert!(state.show_menu() && !state.show_connections());
    assert_eq!(state.menu, Menu::opened());
    // Back from a tile closes it, and it opens at the first one again.
    press(&mut state, &[KeyAction::Right, KeyAction::Back]);
    assert!(state.show_connections());
    press(&mut state, &[KeyAction::Select]);
    assert_eq!(state.menu, Menu::opened());
    // AA - CarPlay too, as the splash tells of the phone until its picture
    // shows.
    assert!(matches!(
        press(&mut state, &[KeyAction::Select]).as_slice(),
        [ClientCommand::ResumeProjection]
    ));
    assert!(state.show_connections());
}

#[test]
fn the_splash_comes_back_after_a_phones_picture_and_a_lost_core() {
    let (tx, _) = mpsc::channel();
    let mut state = real_changer();
    // A snapshot without a phone leaves the menu open.
    let idle = state.snapshot.clone();
    apply_snapshot(&mut state, idle.clone(), &tx);
    assert!(state.show_menu());
    let mut streaming = idle.clone();
    streaming.projection.phone_connected = true;
    streaming.projection.streaming = true;
    apply_snapshot(&mut state, streaming, &tx);
    assert!(state.show_projection());
    apply_snapshot(&mut state, idle.clone(), &tx);
    assert!(state.show_connections());
    state.menu = Menu::opened();
    state.disconnect_projection();
    assert!(!state.show_connections() && !state.show_menu());
    state.core_connected = true;
    apply_snapshot(&mut state, idle, &tx);
    assert!(state.show_connections());
}

#[test]
fn the_menu_opens_only_with_a_real_cd_changer() {
    let mut state = real_changer();
    assert!(state.show_menu());
    for changer in [
        None,
        Some(Changer::Off),
        Some(Changer::Waiting),
        Some(Changer::Emulated),
    ] {
        state.snapshot.vehicle.changer = changer;
        for menu in [Menu::default(), Menu::opened()] {
            state.menu = menu.clone();
            assert!(!state.show_menu() && !state.show_connections());
            assert!(press(&mut state, &[KeyAction::Select]).is_empty());
            assert_eq!(state.menu, menu);
        }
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
fn the_knob_goes_round_the_tiles_and_up_and_down_change_row() {
    let mut state = real_changer();
    let view = state.menu.view(&state.snapshot.phones);
    assert!(view.grid);
    assert_eq!(
        view.items
            .iter()
            .map(|(label, _)| label.as_str())
            .collect::<Vec<_>>(),
        ["AA - CarPlay", "Pair phone", "Wireless", "Paired phones"]
    );
    // From the top left: top right, bottom right, bottom left and back when
    // turned right, and the other way round when turned left.
    for (turn, order) in [
        (KeyAction::Right, [1, 3, 2, 0]),
        (KeyAction::Left, [2, 3, 1, 0]),
    ] {
        let mut seen = Vec::new();
        for _ in 0..4 {
            press(&mut state, &[turn]);
            seen.push(state.menu.selected);
        }
        assert_eq!(seen, order);
    }
    press(&mut state, &[KeyAction::Right, KeyAction::Down]);
    assert_eq!(state.menu.selected, 3);
    press(&mut state, &[KeyAction::Up]);
    assert_eq!(state.menu.selected, 1);
}

#[test]
fn wireless_turns_on_and_off_and_shows_its_password_when_asked() {
    let mut state = real_changer();
    // Below AA - CarPlay.
    assert!(press(&mut state, &[KeyAction::Down, KeyAction::Select]).is_empty());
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
            selected: 2,
            ..Menu::opened()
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
    // Top right.
    assert!(matches!(
        press(&mut state, &[KeyAction::Right, KeyAction::Select]).as_slice(),
        [ClientCommand::Choose {
            choice: MenuChoice::Pairing(true)
        }]
    ));
    state.snapshot.phones.pairing_left = Some(118);
    assert_eq!(labels(&state)[1], ("Pair phone".into(), "118 s".into()));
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
    // Bottom right.
    assert!(matches!(
        press(
            &mut state,
            &[KeyAction::Right, KeyAction::Right, KeyAction::Select]
        )
        .as_slice(),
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
    assert_eq!(state.menu.page, Page::Phone(PhoneId("apple".into())));
    assert_eq!(state.menu.view(&state.snapshot.phones).title, "iPhone");
    assert!(matches!(
        press(&mut state, &[KeyAction::Right, KeyAction::Select]).as_slice(),
        [ClientCommand::Choose {
            choice: MenuChoice::Forget(PhoneId(id))
        }] if id == "apple"
    ));
    assert_eq!((&state.menu.page, state.menu.selected), (&Page::Phones, 1));
    assert!(matches!(
        press(
            &mut state,
            &[KeyAction::Up, KeyAction::Select, KeyAction::Select]
        )
        .as_slice(),
        [ClientCommand::Choose {
            choice: MenuChoice::Disconnect(PhoneId(id))
        }] if id == "pixel"
    ));
    // Back, from the phone's page, then the list's.
    press(&mut state, &[KeyAction::Select, KeyAction::Back]);
    assert_eq!(state.menu.page, Page::Phones);
    press(&mut state, &[KeyAction::Left, KeyAction::Select]);
    assert_eq!((state.menu.page, state.menu.selected), (Page::Home, 3));
}

#[test]
fn highlighted_phone_follows_the_device_or_moves_to_back_when_removed() {
    let mut state = real_changer();
    let (tx, _) = mpsc::channel();
    open_phones(&mut state);
    let mut snapshot = state.snapshot.clone();
    snapshot.phones.paired.reverse();
    apply_snapshot(&mut state, snapshot, &tx);
    assert_eq!(state.menu.selected, 1);
    let mut snapshot = state.snapshot.clone();
    snapshot.phones.paired[1].id = PhoneId("replacement".into());
    apply_snapshot(&mut state, snapshot, &tx);
    assert_eq!(labels(&state)[state.menu.selected].0, "Back");
    assert!(press(&mut state, &[KeyAction::Select]).is_empty());
    assert_eq!(state.menu.page, Page::Home);
}

#[test]
fn phone_actions_follow_the_selected_device_across_refreshes() {
    let mut state = real_changer();
    open_phones(&mut state);
    press(&mut state, &[KeyAction::Select]);
    // Both names can change and sort into the opposite order.
    state.snapshot.phones.paired.reverse();
    state.snapshot.phones.paired[1].name = "Renamed".into();
    assert_eq!(state.menu.view(&state.snapshot.phones).title, "Renamed");
    assert!(matches!(
        press(&mut state, &[KeyAction::Down, KeyAction::Select]).as_slice(),
        [ClientCommand::Choose { choice: MenuChoice::Forget(PhoneId(id)) }] if id == "pixel"
    ));
    assert_eq!(state.menu.selected, 1);
    press(&mut state, &[KeyAction::Select]);
    state.snapshot.phones.paired[0].name = "Renamed".into();
    state.snapshot.phones.paired.reverse();
    assert!(matches!(
        press(&mut state, &[KeyAction::Select]).as_slice(),
        [ClientCommand::Choose { choice: MenuChoice::Disconnect(PhoneId(id)) }] if id == "pixel"
    ));
}

#[test]
fn replacing_the_selected_phone_with_a_namesake_cancels_both_actions() {
    for row in [0, 1] {
        let mut state = real_changer();
        open_phones(&mut state);
        press(&mut state, &[KeyAction::Select]);
        if row == 1 {
            press(&mut state, &[KeyAction::Down]);
        }
        state.snapshot.phones.paired[0].id = PhoneId("different".into());
        let view = state.menu.view(&state.snapshot.phones);
        assert_eq!(view.items, [("Back".into(), String::new())]);
        assert_eq!(view.selected, 0);
        assert!(press(&mut state, &[KeyAction::Select]).is_empty());
        assert_eq!(state.menu.page, Page::Phones);
    }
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
    state.menu = Menu::opened();
    assert!(state.show_menu() && !state.show_projection());
    assert!(press(&mut state, &[KeyAction::Right]).is_empty());
    // Closed, the splash says which phone is there, and the next snapshot
    // does not bring its picture back.
    state.snapshot.projection.phone_name = "Pixel 10".into();
    assert!(press(&mut state, &[KeyAction::Back]).is_empty());
    let snapshot = state.snapshot.clone();
    apply_snapshot(&mut state, snapshot, &mpsc::channel().0);
    assert!(state.show_connections() && state.host_ui);
    assert_eq!(idle_text(&state), "Connected to Pixel 10");
    assert!(matches!(
        press(&mut state, &[KeyAction::Select, KeyAction::Select]).as_slice(),
        [ClientCommand::ResumeProjection]
    ));
    assert!(!state.host_ui && state.show_projection());
}
