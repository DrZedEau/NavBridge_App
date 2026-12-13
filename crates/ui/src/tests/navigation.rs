use std::sync::mpsc;
use std::time::Instant;

use crate::config::KeyboardConfig;
use crate::input::{KeyAction, KeyMap};
use crate::{actions::*, projection::*, state::*};
use navbridge_common::{ClientCommand, NavigationKey, ReverseView, TouchKind};

fn connected_projection() -> UiState {
    let mut state = UiState {
        core_connected: true,
        ..UiState::default()
    };
    state.snapshot.projection.phone_connected = true;
    state.snapshot.projection.streaming = true;
    state
}

#[test]
fn page_keys_set_day_and_night_once_per_press() {
    let config: KeyboardConfig =
        toml::from_str(include_str!("../../../../config/keyboard.toml")).unwrap();
    let map = KeyMap::new(&config).unwrap();
    for (key, night) in [
        (slint::platform::Key::PageUp, false),
        (slint::platform::Key::PageDown, true),
    ] {
        let text: slint::SharedString = key.into();
        let action = map.action_for(text.as_str()).unwrap();
        assert_eq!(action, KeyAction::NightMode(night));
        {
            let mut state = UiState::default();
            let (tx, rx) = mpsc::channel();
            handle_key_event(&mut state, action, true, false, &tx);
            handle_key_event(&mut state, action, true, true, &tx);
            handle_key_event(&mut state, action, false, false, &tx);
            assert!(matches!(
                rx.try_recv(),
                Ok(ClientCommand::SetNightMode { enabled }) if enabled == night
            ));
            assert!(rx.try_recv().is_err());
        }
    }
}

#[test]
fn control_and_alt_report_the_parking_brake_once_per_press() {
    let config: KeyboardConfig =
        toml::from_str(include_str!("../../../../config/keyboard.toml")).unwrap();
    let map = KeyMap::new(&config).unwrap();
    for (key, engaged) in [
        (slint::platform::Key::Control, true),
        (slint::platform::Key::ControlR, true),
        (slint::platform::Key::Alt, false),
    ] {
        let text: slint::SharedString = key.into();
        let action = map.action_for(text.as_str()).unwrap();
        assert_eq!(action, KeyAction::ParkingBrake(engaged));
        {
            let mut state = UiState::default();
            let (tx, rx) = mpsc::channel();
            handle_key_event(&mut state, action, true, false, &tx);
            handle_key_event(&mut state, action, true, true, &tx);
            handle_key_event(&mut state, action, false, false, &tx);
            assert!(matches!(
                rx.try_recv(),
                Ok(ClientCommand::SetParkingBrake { engaged: sent }) if sent == engaged
            ));
            assert!(rx.try_recv().is_err());
        }
    }
}

#[test]
fn older_keyboard_files_get_the_mode_and_play_pause_keys() {
    let config: KeyboardConfig = toml::from_str(
        r#"
        [bindings]
        up = ["Up"]
        down = ["Down"]
        left = ["Left"]
        right = ["Right"]
        select = ["Return"]
        back = ["Backspace"]
        home = ["Escape"]
        quit = ["Q"]
        toggle_night_mode = ["Tab"]
        pause_music = ["P"]
        resume_music = ["S"]
        "#,
    )
    .unwrap();
    let map = KeyMap::new(&config).unwrap();
    let page_up: slint::SharedString = slint::platform::Key::PageUp.into();
    let tab: slint::SharedString = slint::platform::Key::Tab.into();
    assert_eq!(
        map.action_for(page_up.as_str()),
        Some(KeyAction::NightMode(false))
    );
    assert_eq!(
        map.action_for("p"),
        Some(KeyAction::Phone(navbridge_common::PhoneAction::PlayPause))
    );
    assert_eq!(map.action_for(tab.as_str()), None);
    assert_eq!(map.action_for("s"), None);
    let (control, alt): (slint::SharedString, slint::SharedString) = (
        slint::platform::Key::Control.into(),
        slint::platform::Key::Alt.into(),
    );
    assert_eq!(
        map.action_for(control.as_str()),
        Some(KeyAction::ParkingBrake(true))
    );
    assert_eq!(
        map.action_for(alt.as_str()),
        Some(KeyAction::ParkingBrake(false))
    );
}

#[test]
fn phone_shortcuts_send_once_and_only_in_connected_phone_view() {
    let config: KeyboardConfig =
        toml::from_str(include_str!("../../../../config/keyboard.toml")).unwrap();
    let map = KeyMap::new(&config).unwrap();
    for (letter, expected) in [
        ("n", navbridge_common::PhoneAction::NextTrack),
        ("b", navbridge_common::PhoneAction::PreviousTrack),
        ("v", navbridge_common::PhoneAction::VoiceAssistant),
        ("a", navbridge_common::PhoneAction::AnswerCall),
        ("e", navbridge_common::PhoneAction::EndCall),
        ("h", navbridge_common::PhoneAction::PhoneHome),
        ("m", navbridge_common::PhoneAction::OpenMaps),
        ("s", navbridge_common::PhoneAction::OpenMedia),
        ("p", navbridge_common::PhoneAction::PlayPause),
    ] {
        let action = map.action_for(letter).unwrap();
        assert_eq!(action, KeyAction::Phone(expected));
        assert_eq!(map.action_for(&letter.to_uppercase()), Some(action));
        let mut state = connected_projection();
        let (tx, rx) = std::sync::mpsc::channel();
        handle_key_event(&mut state, action, true, false, &tx);
        handle_key_event(&mut state, action, true, true, &tx);
        handle_key_event(&mut state, action, false, false, &tx);
        assert!(
            matches!(rx.try_recv(), Ok(ClientCommand::PhoneAction { action }) if action == expected)
        );
        assert!(rx.try_recv().is_err());
        state.snapshot.projection.phone_connected = false;
        handle_key_event(&mut state, action, true, false, &tx);
        state.snapshot.projection.phone_connected = true;
        state.snapshot.vehicle.reverse = Some(true);
        state.snapshot.reverse_view = ReverseView::Pdc;
        handle_key_event(&mut state, action, true, false, &tx);
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn projection_keys_forward_press_release_without_leaving_projection() {
    for (action, expected) in [
        (KeyAction::Up, NavigationKey::Up),
        (KeyAction::Down, NavigationKey::Down),
        (KeyAction::Left, NavigationKey::Left),
        (KeyAction::Right, NavigationKey::Right),
        (KeyAction::Select, NavigationKey::Select),
        (KeyAction::Back, NavigationKey::Back),
    ] {
        let (tx, rx) = mpsc::channel();
        let mut state = connected_projection();
        handle_key_event(&mut state, action, true, false, &tx);
        handle_key_event(&mut state, action, true, true, &tx);
        handle_key_event(&mut state, action, false, false, &tx);
        let commands: Vec<_> = rx.try_iter().collect();
        assert_eq!(commands.len(), 2);
        assert!(
            matches!(commands[0], ClientCommand::NavigationInput { key, pressed: true } if key == expected)
        );
        assert!(
            matches!(commands[1], ClientCommand::NavigationInput { key, pressed: false } if key == expected)
        );
    }
}

#[test]
fn core_hello_applies_the_configured_aspect_ratio() {
    use navbridge_common::AspectRatio::{FourThree, Wide};
    let (tx, rx) = mpsc::channel();
    let size = |rx: &mpsc::Receiver<ClientCommand>| match rx.try_recv() {
        Ok(ClientCommand::SetFrameSize { width, height }) => (width, height),
        other => panic!("unexpected {other:?}"),
    };
    // Nothing chosen yet: frontend.toml's, whichever it is.
    let mut state = UiState {
        frame_size: (320, 240),
        ..UiState::default()
    };
    core_hello(&mut state, None, &tx);
    assert_eq!((state.frame_size, size(&rx)), ((320, 240), (320, 240)));
    // Settings' choice replaces it, once, with no frames asked in the old shape.
    core_hello(&mut state, Some(Wide), &tx);
    assert_eq!((state.frame_size, size(&rx)), ((400, 240), (400, 240)));
    assert!(rx.try_recv().is_err());
    let mut state = UiState {
        frame_size: (800, 480),
        ..UiState::default()
    };
    core_hello(&mut state, Some(FourThree), &tx);
    assert_eq!((state.frame_size, size(&rx)), ((640, 480), (640, 480)));
}

#[test]
fn a_shape_the_menu_chooses_applies_at_once() {
    use navbridge_common::AspectRatio::FourThree;
    let (tx, rx) = mpsc::channel();
    let mut state = UiState {
        frame_size: (800, 480),
        held_navigation: Some(NavigationKey::Select),
        ..UiState::default()
    };
    core_aspect_ratio(&mut state, FourThree, &tx);
    let commands: Vec<_> = rx.try_iter().collect();
    assert!(matches!(
        commands[..],
        [
            ClientCommand::NavigationInput {
                key: NavigationKey::Select,
                pressed: false
            },
            ClientCommand::SetFrameSize {
                width: 640,
                height: 480
            }
        ]
    ));
    assert_eq!(state.frame_size, (640, 480));
    assert_eq!(state.held_navigation, None);
}

#[test]
fn the_phones_further_keys_act_as_its_other_commands_do() {
    use navbridge_common::{InputAction as Input, PhoneAction as Phone};
    let shipped = include_str!("../../../../config/keyboard.toml");
    for (name, input, phone) in [
        ("phone_menu", Input::PhoneMenu, Phone::PhoneMenu),
        ("phone_music", Input::PhoneMusic, Phone::PhoneMusic),
        ("phone_contacts", Input::PhoneContacts, Phone::PhoneContacts),
        ("phone_calendar", Input::PhoneCalendar, Phone::PhoneCalendar),
        ("phone_settings", Input::PhoneSettings, Phone::PhoneSettings),
        (
            "phone_notification",
            Input::PhoneNotification,
            Phone::PhoneNotification,
        ),
        (
            "phone_app_switch",
            Input::PhoneAppSwitch,
            Phone::PhoneAppSwitch,
        ),
        ("phone_radio", Input::PhoneRadio, Phone::PhoneRadio),
        ("phone_tel", Input::PhoneTel, Phone::PhoneTel),
    ] {
        // No key until keyboard.toml gives one.
        let config: KeyboardConfig = toml::from_str(shipped).unwrap();
        assert_eq!(KeyMap::new(&config).unwrap().action_for("t"), None);
        let bound = shipped.replace(&format!("{name} = []"), &format!("{name} = [\"T\"]"));
        let config: KeyboardConfig = toml::from_str(&bound).unwrap();
        let key = KeyMap::new(&config).unwrap().action_for("t");
        assert_eq!(key, Some(KeyAction::Phone(phone)), "{name}");
        // A car button sends it once, while Android Auto's screen shows.
        let (tx, rx) = mpsc::channel();
        let mut state = connected_projection();
        handle_key_event(&mut state, input.into(), true, false, &tx);
        handle_key_event(&mut state, input.into(), false, false, &tx);
        assert!(
            matches!(rx.try_recv(), Ok(ClientCommand::PhoneAction { action }) if action == phone),
            "{name}"
        );
        assert!(rx.try_recv().is_err(), "{name}");
        // Elsewhere, it does nothing.
        state.snapshot.projection.phone_connected = false;
        handle_key_event(&mut state, input.into(), true, false, &tx);
        assert!(rx.try_recv().is_err(), "{name}");
    }
}

#[test]
fn a_car_buttons_key_code_goes_to_the_phone_as_its_other_keys_do() {
    use navbridge_common::{InputAction, PhoneAction};
    let input = InputAction::PhoneKey(2);
    let (tx, rx) = mpsc::channel();
    let mut state = connected_projection();
    handle_key_event(&mut state, input.into(), true, false, &tx);
    handle_key_event(&mut state, input.into(), false, false, &tx);
    assert!(matches!(
        rx.try_recv(),
        Ok(ClientCommand::PhoneAction {
            action: PhoneAction::Key(2)
        })
    ));
    assert!(rx.try_recv().is_err());
    state.snapshot.projection.phone_connected = false;
    handle_key_event(&mut state, input.into(), true, false, &tx);
    assert!(rx.try_recv().is_err());
}

#[test]
fn touches_on_the_projection_reach_the_phone_in_its_pixels() {
    let (tx, rx) = mpsc::channel();
    let mut state = connected_projection();
    let touch = |rx: &mpsc::Receiver<ClientCommand>| match rx.try_recv() {
        Ok(ClientCommand::Touch { kind, x, y }) => Some((kind, x, y)),
        _ => None,
    };
    // The 400x240 window's points, in Android Auto's 800x480.
    touch_projection(&mut state, 0, 200.0, 120.0, &tx);
    assert_eq!(touch(&rx), Some((TouchKind::Down, 400, 240)));
    // Moves come at most every TOUCH_MOVE_INTERVAL.
    touch_projection(&mut state, 1, 201.0, 121.0, &tx);
    assert_eq!(touch(&rx), None);
    state.touch_moved_at = Instant::now().checked_sub(TOUCH_MOVE_INTERVAL * 2);
    touch_projection(&mut state, 1, 210.0, 125.0, &tx);
    assert_eq!(touch(&rx), Some((TouchKind::Move, 420, 250)));
    // The release, past the edge, stays on it.
    touch_projection(&mut state, 2, 400.0, 250.0, &tx);
    assert_eq!(touch(&rx), Some((TouchKind::Up, 799, 479)));
    // Nothing held: no move or release.
    touch_projection(&mut state, 1, 10.0, 10.0, &tx);
    touch_projection(&mut state, 2, 10.0, 10.0, &tx);
    assert_eq!(touch(&rx), None);
    // Reverse takes over mid-gesture and releases the phone's finger.
    touch_projection(&mut state, 0, 10.0, 10.0, &tx);
    assert_eq!(touch(&rx), Some((TouchKind::Down, 20, 20)));
    let mut snapshot = state.snapshot.clone();
    snapshot.vehicle.reverse = Some(true);
    snapshot.reverse_view = ReverseView::Pdc;
    apply_snapshot(&mut state, snapshot, &tx);
    assert_eq!(touch(&rx), Some((TouchKind::Up, 20, 20)));
    // Without the projection on screen, touches go nowhere.
    touch_projection(&mut state, 0, 10.0, 10.0, &tx);
    assert!(rx.try_recv().is_err());
}

#[test]
fn on_a_4_3_panel_touches_stay_between_the_phones_margins() {
    let (tx, rx) = mpsc::channel();
    let touch = |rx: &mpsc::Receiver<ClientCommand>| match rx.try_recv() {
        Ok(ClientCommand::Touch { kind, x, y }) => Some((kind, x, y)),
        _ => None,
    };
    // The same points, at the panel's scale and twice it.
    for frame_size in [(320, 240), (640, 480)] {
        let mut state = UiState {
            frame_size,
            ..connected_projection()
        };
        assert_eq!(state.ui_width(), 320);
        touch_projection(&mut state, 0, 160.0, 120.0, &tx);
        assert_eq!(touch(&rx), Some((TouchKind::Down, 320, 240)));
        // The release, past the edge, stays on the part the phone draws in.
        touch_projection(&mut state, 2, 330.0, 250.0, &tx);
        assert_eq!(touch(&rx), Some((TouchKind::Up, 639, 479)));
    }
}

#[test]
fn car_buttons_act_as_the_keyboard_bindings_of_the_same_name() {
    use navbridge_common::InputAction::*;
    let table: toml::Table =
        toml::from_str(include_str!("../../../../config/keyboard.toml")).unwrap();
    let bindings = table["bindings"].as_table().unwrap();
    for action in [
        Up,
        Down,
        Left,
        Right,
        Select,
        Back,
        Home,
        NormalMode,
        NightMode,
        ParkingBrakeOn,
        ParkingBrakeOff,
        NextTrack,
        PreviousTrack,
        VoiceAssistant,
        AnswerCall,
        EndCall,
        PhoneHome,
        OpenMaps,
        OpenMedia,
        PlayPause,
        PhoneMenu,
        PhoneMusic,
        PhoneContacts,
        PhoneCalendar,
        PhoneSettings,
        PhoneNotification,
        PhoneAppSwitch,
        PhoneRadio,
        PhoneTel,
    ] {
        let name = serde_json::to_value(action).unwrap();
        let name = name.as_str().unwrap();
        assert!(bindings.contains_key(name), "{name} is not a key binding");
    }
    assert_eq!(KeyAction::from(Select), KeyAction::Select);
    assert_eq!(KeyAction::from(NightMode), KeyAction::NightMode(true));
    assert_eq!(
        KeyAction::from(ParkingBrakeOff),
        KeyAction::ParkingBrake(false)
    );
    assert_eq!(
        KeyAction::from(PlayPause),
        KeyAction::Phone(navbridge_common::PhoneAction::PlayPause)
    );
}

#[test]
fn keyboard_config_maps_backspace_and_home_keys() {
    let config: KeyboardConfig =
        toml::from_str(include_str!("../../../../config/keyboard.toml")).unwrap();
    let keymap = KeyMap::new(&config).unwrap();
    for (key, action) in [
        (slint::platform::Key::Backspace, KeyAction::Back),
        (
            slint::platform::Key::Escape,
            KeyAction::Phone(navbridge_common::PhoneAction::PhoneHome),
        ),
        (
            slint::platform::Key::Home,
            KeyAction::Phone(navbridge_common::PhoneAction::PhoneHome),
        ),
        (slint::platform::Key::Return, KeyAction::Select),
    ] {
        let text: slint::SharedString = key.into();
        assert_eq!(keymap.action_for(text.as_str()), Some(action));
    }
}
