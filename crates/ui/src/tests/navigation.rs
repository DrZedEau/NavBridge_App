use std::sync::mpsc;
use std::time::Instant;

use crate::config::KeyboardConfig;
use crate::input::{KeyAction, KeyMap};
use crate::{actions::*, projection::*, render::*, settings_page::*, state::*, LedState};
use navbridge_common::{
    AppSnapshot, ClientCommand, GnssSnapshot, GnssStatus, MemoryUsage, NavigationKey, Position,
    ReverseView, Satellites, TouchKind, VideoCodec,
};

fn connected_projection() -> UiState {
    let mut state = UiState {
        screen: Screen::Phone,
        core_connected: true,
        ..UiState::default()
    };
    state.snapshot.projection.phone_connected = true;
    state
}

#[test]
fn page_keys_set_day_and_night_once_per_press_on_every_screen() {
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
        for screen in [
            Screen::Menu,
            Screen::Phone,
            Screen::System,
            Screen::Settings,
        ] {
            let mut state = UiState {
                screen,
                ..UiState::default()
            };
            let (tx, rx) = mpsc::channel();
            handle_key_event(&mut state, action, true, false, &tx);
            handle_key_event(&mut state, action, true, true, &tx);
            handle_key_event(&mut state, action, false, false, &tx);
            assert!(matches!(
                rx.try_recv(),
                Ok(ClientCommand::SetNightMode { enabled }) if enabled == night
            ));
            assert!(rx.try_recv().is_err());
            assert_eq!(state.screen, screen);
        }
    }
}

#[test]
fn control_and_alt_report_the_parking_brake_once_per_press_on_every_screen() {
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
        for screen in [
            Screen::Menu,
            Screen::Phone,
            Screen::System,
            Screen::Settings,
        ] {
            let mut state = UiState {
                screen,
                ..UiState::default()
            };
            let (tx, rx) = mpsc::channel();
            handle_key_event(&mut state, action, true, false, &tx);
            handle_key_event(&mut state, action, true, true, &tx);
            handle_key_event(&mut state, action, false, false, &tx);
            assert!(matches!(
                rx.try_recv(),
                Ok(ClientCommand::SetParkingBrake { engaged: sent }) if sent == engaged
            ));
            assert!(rx.try_recv().is_err());
            assert_eq!(state.screen, screen);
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
        assert_eq!(state.screen, Screen::Phone);
        state.snapshot.projection.phone_connected = false;
        handle_key_event(&mut state, action, true, false, &tx);
        state.snapshot.projection.phone_connected = true;
        state.screen = Screen::System;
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
        assert_eq!(state.screen, Screen::Phone);
    }
}

#[test]
fn home_releases_phone_key_hides_projection_and_returns_to_menu() {
    let (tx, rx) = mpsc::channel();
    let mut state = connected_projection();
    handle_key_event(&mut state, KeyAction::Select, true, false, &tx);
    handle_key_event(&mut state, KeyAction::Home, true, false, &tx);
    handle_key_event(&mut state, KeyAction::Select, false, false, &tx);
    assert_eq!(state.screen, Screen::Menu);
    assert!(state.projection_hidden_by_phone);
    let commands: Vec<_> = rx.try_iter().collect();
    assert_eq!(commands.len(), 3);
    assert!(matches!(
        commands[1],
        ClientCommand::NavigationInput { pressed: false, .. }
    ));
    assert!(matches!(commands[2], ClientCommand::HideProjection));
    // Already in the menu: nothing more to hide.
    handle_key_event(&mut state, KeyAction::Home, true, false, &tx);
    assert!(rx.try_recv().is_err());
}

#[test]
fn menu_entry_release_does_not_click_phone_and_waiting_view_sends_nothing() {
    let (tx, rx) = mpsc::channel();
    let mut state = UiState::default();
    handle_key_event(&mut state, KeyAction::Select, true, false, &tx);
    assert_eq!(state.screen, Screen::Phone);
    state.core_connected = true;
    state.snapshot.projection.phone_connected = true;
    handle_key_event(&mut state, KeyAction::Select, false, false, &tx);
    assert!(
        rx.try_recv().is_err(),
        "the menu's Select release reached the phone"
    );
    // Until a phone connects, the projection view has nothing to act on.
    state.snapshot.projection.phone_connected = false;
    state.snapshot.usb.selected = Some(navbridge_common::UsbDeviceInfo::default());
    for action in [KeyAction::Select, KeyAction::Right, KeyAction::Home] {
        handle_key_event(&mut state, action, true, false, &tx);
    }
    assert!(rx.try_recv().is_err());
}

#[test]
fn system_round_trip_preserves_phone_session_and_keyboard_routing() {
    let (tx, rx) = mpsc::channel();
    let mut state = connected_projection();
    // Menu, left to System (the last tile), back, right to Phone.
    for action in [
        KeyAction::Home,
        KeyAction::Left,
        KeyAction::Select,
        KeyAction::Back,
        KeyAction::Right,
        KeyAction::Select,
    ] {
        handle_key_event(&mut state, action, true, false, &tx);
        handle_key_event(&mut state, action, false, false, &tx);
    }
    assert_eq!(state.screen, Screen::Phone);
    assert!(!state.projection_hidden_by_phone);
    assert!(matches!(rx.try_recv(), Ok(ClientCommand::HideProjection)));
    assert!(matches!(rx.try_recv(), Ok(ClientCommand::ResumeProjection)));
    assert!(
        rx.try_recv().is_err(),
        "leaving and reopening a connected session only moves its video focus"
    );
    handle_key_event(&mut state, KeyAction::Right, true, false, &tx);
    handle_key_event(&mut state, KeyAction::Right, false, false, &tx);
    assert!(matches!(
        rx.try_recv(),
        Ok(ClientCommand::NavigationInput {
            key: NavigationKey::Right,
            pressed: true
        })
    ));
    assert!(matches!(
        rx.try_recv(),
        Ok(ClientCommand::NavigationInput {
            key: NavigationKey::Right,
            pressed: false
        })
    ));
}

#[test]
fn reopening_streaming_session_does_not_retry_connection() {
    let (tx, rx) = mpsc::channel();
    let mut state = connected_projection();
    state.screen = Screen::Menu;
    state.snapshot.projection.phone_connected = false;
    state.snapshot.projection.streaming = true;
    handle_key_event(&mut state, KeyAction::Select, true, false, &tx);
    assert_eq!(state.screen, Screen::Phone);
    assert!(matches!(rx.try_recv(), Ok(ClientCommand::ResumeProjection)));
    assert!(rx.try_recv().is_err());
}

#[test]
fn menu_tiles_wrap_and_open_their_screens() {
    let (tx, rx) = mpsc::channel();
    let mut state = UiState::default();
    // From Phone, left wraps round to System.
    handle_key_event(&mut state, KeyAction::Left, true, false, &tx);
    assert_eq!(state.menu_index, 2);
    handle_key_event(&mut state, KeyAction::Right, true, false, &tx);
    assert_eq!(state.menu_index, 0);
    for (index, screen) in [
        (0, Screen::Phone),
        (1, Screen::Settings),
        (2, Screen::System),
    ] {
        state.screen = Screen::Menu;
        state.menu_index = index;
        handle_key_event(&mut state, KeyAction::Select, true, false, &tx);
        assert_eq!(state.screen, screen);
        // Back returns to the menu, here even from the phone's waiting view.
        handle_key_event(&mut state, KeyAction::Back, true, false, &tx);
        assert_eq!(state.screen, Screen::Menu);
    }
    assert!(rx.try_recv().is_err(), "no phone, nothing for the core");
    // System's four pages, the I-Bus last, wrap both ways.
    state.screen = Screen::System;
    state.system_page = 0;
    handle_key_event(&mut state, KeyAction::Left, true, false, &tx);
    assert_eq!(state.system_page, 3);
    handle_key_event(&mut state, KeyAction::Right, true, false, &tx);
    assert_eq!(state.system_page, 0);
}

#[test]
fn settings_lists_its_pages_and_enter_opens_one() {
    let (tx, rx) = mpsc::channel();
    let mut state = UiState {
        screen: Screen::Settings,
        core_connected: true,
        ..UiState::default()
    };
    let press = |state: &mut UiState, action| handle_key_event(state, action, true, false, &tx);
    // The list, in this order; Left/Right, or Up/Down, move along it, and
    // wrap.
    let titles: Vec<_> = SETTINGS_PAGES.iter().map(|page| page.title()).collect();
    assert_eq!(
        titles,
        [
            "Application",
            "Wireless",
            "Audio",
            "Video",
            "IBUS Integration"
        ]
    );
    assert_eq!(state.settings_page, None);
    press(&mut state, KeyAction::Right);
    press(&mut state, KeyAction::Down);
    assert_eq!(settings_choice(&state), 2);
    press(&mut state, KeyAction::Up);
    press(&mut state, KeyAction::Left);
    press(&mut state, KeyAction::Left);
    assert_eq!(settings_choice(&state), 4);
    // Enter opens the page, on its first row, even without the core.
    state.core_connected = false;
    press(&mut state, KeyAction::Select);
    assert_eq!(state.settings_page, Some(SettingsPage::Ibus));
    assert_eq!(selected_setting(&state), Setting::AutoSwitch);
    // Back returns to the list, on the same line, then to the menu.
    press(&mut state, KeyAction::Back);
    assert_eq!((state.settings_page, settings_choice(&state)), (None, 4));
    press(&mut state, KeyAction::Back);
    assert_eq!(state.screen, Screen::Menu);
    // The menu's Settings tile opens the list, on its first line.
    state.menu_index = 1;
    press(&mut state, KeyAction::Select);
    assert_eq!(
        (state.screen, state.settings_page, settings_choice(&state)),
        (Screen::Settings, None, 0)
    );
    press(&mut state, KeyAction::Select);
    assert_eq!(state.settings_page, Some(SettingsPage::Application));
    assert_eq!(selected_setting(&state), Setting::Theme);
    // Escape leaves from a page too, and the tile opens the list again.
    press(&mut state, KeyAction::Home);
    assert_eq!(state.screen, Screen::Menu);
    press(&mut state, KeyAction::Select);
    assert_eq!(state.settings_page, None);
    assert!(rx.try_recv().is_err(), "moving around changed a setting");
}

#[test]
fn settings_rows_are_chosen_with_left_right_and_enter_opens_or_switches_them() {
    let (tx, rx) = mpsc::channel();
    let mut state = UiState {
        screen: Screen::Settings,
        core_connected: true,
        ..UiState::default()
    };
    let press = |state: &mut UiState, action, repeat| {
        handle_key_event(state, action, true, repeat, &tx);
    };
    open_settings_page(&mut state, SettingsPage::Wireless);
    assert_eq!(selected_setting(&state), Setting::Hotspot);
    // Left/Right only move between the page's rows, and wrap.
    press(&mut state, KeyAction::Right, false);
    assert_eq!(selected_setting(&state), Setting::Password);
    press(&mut state, KeyAction::Left, false);
    press(&mut state, KeyAction::Left, false);
    // The page's last row.
    assert_eq!(selected_setting(&state), Setting::Disconnect);
    press(&mut state, KeyAction::Right, false);
    assert_eq!(selected_setting(&state), Setting::Hotspot);
    assert!(rx.try_recv().is_err(), "choosing a row changed it");
    // Enter flips the hotspot's switch without opening its row, once
    // per press.
    press(&mut state, KeyAction::Select, false);
    press(&mut state, KeyAction::Select, true);
    assert!(!state.settings_editing);
    assert!(matches!(
        rx.try_recv(),
        Ok(ClientCommand::SetWireless { enabled: true })
    ));
    assert!(rx.try_recv().is_err(), "a held key switched it twice");
    // Left/Right still move on to the next row.
    press(&mut state, KeyAction::Right, false);
    assert_eq!(selected_setting(&state), Setting::Password);
    assert!(rx.try_recv().is_err());
    press(&mut state, KeyAction::Left, false);
    // A phone on USB does not stop it; a missing core does.
    state.snapshot.usb.selected = Some(navbridge_common::UsbDeviceInfo::default());
    press(&mut state, KeyAction::Select, false);
    assert!(matches!(
        rx.try_recv(),
        Ok(ClientCommand::SetWireless { enabled: false })
    ));
    state.core_connected = false;
    press(&mut state, KeyAction::Select, false);
    assert!(rx.try_recv().is_err());
    state.core_connected = true;
    // Enter opens the other rows, as the default phone's, and closes them
    // again, then Back returns to the list.
    press(&mut state, KeyAction::Right, false);
    press(&mut state, KeyAction::Right, false);
    assert_eq!(selected_setting(&state), Setting::DefaultPhone);
    press(&mut state, KeyAction::Select, false);
    assert!(state.settings_editing);
    press(&mut state, KeyAction::Select, false);
    assert!(!state.settings_editing);
    press(&mut state, KeyAction::Back, false);
    assert_eq!(
        (state.screen, state.settings_page),
        (Screen::Settings, None)
    );
    // Without the core, the page opens but a row does not.
    state.core_connected = false;
    press(&mut state, KeyAction::Select, false);
    assert_eq!(state.settings_page, Some(SettingsPage::Wireless));
    press(&mut state, KeyAction::Right, false);
    press(&mut state, KeyAction::Select, false);
    assert!(!state.settings_editing);
    assert!(rx.try_recv().is_err());
}

#[test]
fn open_rows_change_the_video_and_the_codec_levels() {
    let (tx, rx) = mpsc::channel();
    let mut state = UiState {
        screen: Screen::Settings,
        core_connected: true,
        ..UiState::default()
    };
    state.snapshot.projection.dpi = 160;
    state.snapshot.system.audio.volume_percent = Some(14);
    state.snapshot.system.audio.call_volume_db = Some(0);
    state.snapshot.system.audio.microphone_percent = Some(48);
    let press = |state: &mut UiState, action, repeat| {
        handle_key_event(state, action, true, repeat, &tx);
    };
    // The DPI, the Video page's first row, switches between 160 and 140.
    open_settings_page(&mut state, SettingsPage::Video);
    assert_eq!(selected_setting(&state), Setting::Dpi);
    press(&mut state, KeyAction::Select, false);
    press(&mut state, KeyAction::Right, false);
    press(&mut state, KeyAction::Left, false);
    assert!(matches!(
        rx.try_recv(),
        Ok(ClientCommand::SetDpi { dpi: 140 })
    ));
    assert!(matches!(
        rx.try_recv(),
        Ok(ClientCommand::SetDpi { dpi: 160 })
    ));
    // Back closes it too.
    press(&mut state, KeyAction::Back, false);
    assert_eq!(state.screen, Screen::Settings);
    // The codec, below the DPI, switches between H.264 and H.265; a held
    // key does not repeat.
    assert_eq!(
        setting_text(&state, Setting::Codec),
        ("Codec", "H.264".into())
    );
    press(&mut state, KeyAction::Right, false);
    press(&mut state, KeyAction::Select, false);
    press(&mut state, KeyAction::Right, false);
    assert!(matches!(
        rx.try_recv(),
        Ok(ClientCommand::SetVideoCodec {
            codec: VideoCodec::H265
        })
    ));
    assert_eq!(
        setting_text(&state, Setting::Codec),
        ("Codec", "H.265".into())
    );
    assert!(!repeats(&state, KeyAction::Left));
    press(&mut state, KeyAction::Left, false);
    assert!(matches!(
        rx.try_recv(),
        Ok(ClientCommand::SetVideoCodec {
            codec: VideoCodec::H264
        })
    ));
    press(&mut state, KeyAction::Back, false);
    // Levels, on the Audio page, move in 1% steps; a held key repeats.
    open_settings_page(&mut state, SettingsPage::Audio);
    assert_eq!(selected_setting(&state), Setting::Volume);
    press(&mut state, KeyAction::Select, false);
    press(&mut state, KeyAction::Right, false);
    press(&mut state, KeyAction::Right, true);
    press(&mut state, KeyAction::Left, false);
    for expected in [15, 16, 15] {
        assert!(matches!(
            rx.try_recv(),
            Ok(ClientCommand::SetVolume { percent }) if percent == expected
        ));
    }
    // The call volume moves in 1 dB steps.
    press(&mut state, KeyAction::Select, false);
    press(&mut state, KeyAction::Right, false);
    press(&mut state, KeyAction::Select, false);
    press(&mut state, KeyAction::Right, false);
    press(&mut state, KeyAction::Right, true);
    press(&mut state, KeyAction::Left, false);
    for expected in [1, 2, 1] {
        assert!(matches!(
            rx.try_recv(),
            Ok(ClientCommand::SetCallVolume { db }) if db == expected
        ));
    }
    assert_eq!(setting_text(&state, Setting::CallVolume).1, "+1 dB");
    press(&mut state, KeyAction::Select, false);
    press(&mut state, KeyAction::Right, false);
    press(&mut state, KeyAction::Select, false);
    press(&mut state, KeyAction::Down, false);
    assert!(matches!(
        rx.try_recv(),
        Ok(ClientCommand::SetMicrophone { percent: 47 })
    ));
    assert_eq!(
        (step(100, true), step(0, false), step(13, false)),
        (100, 0, 12)
    );
    // Nothing is sent past either end, or without the codec.
    state.snapshot.system.audio.microphone_percent = Some(0);
    press(&mut state, KeyAction::Down, false);
    press(&mut state, KeyAction::Down, true);
    assert!(rx.try_recv().is_err());
    assert_eq!(moved(Some(100), true), None);
    assert_eq!(
        (louder(Some(18), true), louder(Some(-12), false)),
        (None, None)
    );
    assert_eq!((decibels(0), decibels(-3)), ("0 dB".into(), "-3 dB".into()));
    state.snapshot.system.audio.microphone_percent = None;
    press(&mut state, KeyAction::Down, false);
    assert!(rx.try_recv().is_err());
    assert_eq!(setting_text(&state, Setting::Microphone).1, "n/a");
    // Nor while calls do not play in the car.
    state.snapshot.system.audio.call_volume_db = None;
    assert_eq!(louder(None, true), None);
    assert_eq!(setting_text(&state, Setting::CallVolume).1, "n/a");
    assert_eq!(setting_text(&state, Setting::Dpi).1, "160");
}

#[test]
fn the_phone_page_pairs_phones_in_wireless_mode() {
    let (tx, rx) = mpsc::channel();
    let mut state = UiState {
        screen: Screen::Phone,
        core_connected: true,
        ..UiState::default()
    };
    // Wireless mode off: nothing to pair with.
    handle_key_event(&mut state, KeyAction::Select, true, false, &tx);
    assert!(rx.try_recv().is_err());
    // Enter switches pairing on, then off again before its time is up.
    state.snapshot.wireless.enabled = true;
    handle_key_event(&mut state, KeyAction::Select, true, false, &tx);
    assert!(matches!(rx.try_recv(), Ok(ClientCommand::StartPairing)));
    assert!(state.snapshot.bluetooth.pairing);
    handle_key_event(&mut state, KeyAction::Select, true, false, &tx);
    assert!(matches!(rx.try_recv(), Ok(ClientCommand::StopPairing)));
    assert!(!state.snapshot.bluetooth.pairing);
    // A held key switches it only once.
    handle_key_event(&mut state, KeyAction::Select, true, true, &tx);
    assert!(rx.try_recv().is_err());
    assert_eq!(state.screen, Screen::Phone);
    // What the page says meanwhile.
    assert_eq!(phone_message(&state), "Waiting for paired phone");
    state.snapshot.bluetooth.pairing = true;
    state.snapshot.bluetooth.name = "NavBridge-984B".into();
    assert_eq!(
        phone_message(&state),
        "On your phone, pair with NavBridge-984B"
    );
    state.snapshot.bluetooth.pairing_seconds = 95;
    assert_eq!(
        phone_message(&state),
        "On your phone, pair with NavBridge-984B\n1:35 left"
    );
    state.snapshot.wireless.enabled = false;
    assert_eq!(phone_message(&state), "Waiting for phone");

    // The phone's code is answered from any screen.
    let mut state = UiState {
        screen: Screen::Settings,
        core_connected: true,
        ..UiState::default()
    };
    let request = navbridge_common::PairingRequest {
        device: "Pixel 7 Pro".into(),
        code: "042137".into(),
    };
    state.snapshot.bluetooth.confirm = Some(request.clone());
    handle_key_event(&mut state, KeyAction::Back, true, false, &tx);
    assert!(matches!(
        rx.try_recv(),
        Ok(ClientCommand::ConfirmPairing { accept: false })
    ));
    assert_eq!(state.screen, Screen::Settings, "Back answered the code");
    state.snapshot.bluetooth.confirm = Some(request);
    state.screen = Screen::System;
    handle_key_event(&mut state, KeyAction::Select, true, false, &tx);
    assert!(matches!(
        rx.try_recv(),
        Ok(ClientCommand::ConfirmPairing { accept: true })
    ));
    assert_eq!(state.screen, Screen::System);
    assert!(rx.try_recv().is_err());
    assert_eq!(spaced("042137"), "042 137");
}

#[test]
fn taps_open_tiles_go_back_turn_pages_and_answer_pairing() {
    let (tx, rx) = mpsc::channel();
    let mut state = UiState {
        core_connected: true,
        ..UiState::default()
    };
    tap_tile(&mut state, 2, &tx);
    assert_eq!(state.screen, Screen::System);
    swipe_system(&mut state, -1);
    assert_eq!(state.system_page, SYSTEM_PAGES - 1);
    swipe_system(&mut state, 1);
    assert_eq!(state.system_page, 0);
    tap_back(&mut state, &tx);
    assert_eq!(state.screen, Screen::Menu);
    // Pages only turn on System.
    swipe_system(&mut state, 1);
    assert_eq!(state.system_page, 0);
    tap_tile(&mut state, 0, &tx);
    assert_eq!(state.screen, Screen::Phone);
    state.snapshot.wireless.enabled = true;
    tap_pair(&mut state, &tx);
    assert!(matches!(rx.try_recv(), Ok(ClientCommand::StartPairing)));
    tap_back(&mut state, &tx);
    assert_eq!(state.screen, Screen::Menu);
    // While the phone's code shows, only its answers take taps.
    state.snapshot.bluetooth.confirm = Some(navbridge_common::PairingRequest {
        device: "Pixel 10".into(),
        code: "042137".into(),
    });
    tap_tile(&mut state, 1, &tx);
    tap_back(&mut state, &tx);
    assert_eq!(state.screen, Screen::Menu);
    assert!(rx.try_recv().is_err());
    answer_pairing(&mut state, false, &tx);
    assert!(matches!(
        rx.try_recv(),
        Ok(ClientCommand::ConfirmPairing { accept: false })
    ));
    assert_eq!(state.screen, Screen::Menu);
    // With no code showing, an answer does nothing.
    answer_pairing(&mut state, true, &tx);
    assert!(rx.try_recv().is_err());
}

#[test]
fn taps_switch_settings_and_step_an_open_level() {
    let (tx, rx) = mpsc::channel();
    let mut state = UiState {
        screen: Screen::Settings,
        core_connected: true,
        ..UiState::default()
    };
    state.snapshot.projection.dpi = 160;
    state.snapshot.system.audio.volume_percent = Some(50);
    // Rows take taps only on their page, while it is open.
    tap_setting(&mut state, place(Setting::Hotspot), 0, &tx);
    open_settings_page(&mut state, SettingsPage::Video);
    tap_setting(&mut state, place(Setting::Hotspot), 0, &tx);
    assert!(rx.try_recv().is_err());
    assert_eq!(selected_setting(&state), Setting::Dpi);
    // The hotspot, the DPI and the codec change with one tap.
    open_settings_page(&mut state, SettingsPage::Wireless);
    tap_setting(&mut state, place(Setting::Hotspot), 0, &tx);
    open_settings_page(&mut state, SettingsPage::Video);
    tap_setting(&mut state, place(Setting::Dpi), 0, &tx);
    tap_setting(&mut state, place(Setting::Codec), 0, &tx);
    let sent: Vec<_> = rx.try_iter().collect();
    assert!(matches!(
        sent[..],
        [
            ClientCommand::SetWireless { enabled: true },
            ClientCommand::SetDpi { dpi: 140 },
            ClientCommand::SetVideoCodec {
                codec: VideoCodec::H265
            }
        ]
    ));
    assert_eq!(selected_setting(&state), Setting::Codec);
    assert!(!state.settings_editing);
    // A level opens; its value's halves step it; its label closes it.
    open_settings_page(&mut state, SettingsPage::Audio);
    let volume = place(Setting::Volume);
    tap_setting(&mut state, volume, 0, &tx);
    assert!(state.settings_editing && selected_setting(&state) == Setting::Volume);
    assert!(rx.try_recv().is_err());
    tap_setting(&mut state, volume, 1, &tx);
    tap_setting(&mut state, volume, 1, &tx);
    tap_setting(&mut state, volume, -1, &tx);
    for expected in [51, 52, 51] {
        assert!(matches!(
            rx.try_recv(),
            Ok(ClientCommand::SetVolume { percent }) if percent == expected
        ));
    }
    // Another row's halves do nothing while it is closed.
    tap_setting(&mut state, place(Setting::CallVolume), 1, &tx);
    assert!(rx.try_recv().is_err());
    tap_setting(&mut state, volume, 0, &tx);
    assert!(!state.settings_editing);
    tap_setting(&mut state, volume, 1, &tx);
    assert!(rx.try_recv().is_err());
    // The microphone, the page's last row, is on screen with the others.
    tap_setting(&mut state, place(Setting::Microphone), 0, &tx);
    assert!(state.settings_editing && selected_setting(&state) == Setting::Microphone);
}

#[test]
fn taps_open_a_settings_page_and_its_title_goes_back_to_the_list() {
    let (tx, rx) = mpsc::channel();
    let mut state = UiState {
        screen: Screen::Settings,
        core_connected: true,
        ..UiState::default()
    };
    // A line of the list opens its page, on its first row.
    tap_settings_page(&mut state, 3, &tx);
    assert_eq!(state.settings_page, Some(SettingsPage::Video));
    assert_eq!(selected_setting(&state), Setting::Dpi);
    // While a page shows, the list takes no taps.
    tap_settings_page(&mut state, 1, &tx);
    assert_eq!(state.settings_page, Some(SettingsPage::Video));
    // The page's title goes back to the list, closing an open row, then the
    // list's to the menu.
    state.settings_editing = true;
    tap_back(&mut state, &tx);
    assert_eq!(
        (state.screen, state.settings_page, state.settings_editing),
        (Screen::Settings, None, false)
    );
    assert_eq!(settings_choice(&state), 3);
    tap_back(&mut state, &tx);
    assert_eq!(state.screen, Screen::Menu);
    // Elsewhere, the list takes no taps either.
    tap_settings_page(&mut state, 2, &tx);
    assert_eq!(state.screen, Screen::Menu);
    // Nor while the phone's code shows.
    state.screen = Screen::Settings;
    state.snapshot.bluetooth.confirm = Some(navbridge_common::PairingRequest {
        device: "Pixel 10".into(),
        code: "042137".into(),
    });
    tap_settings_page(&mut state, 2, &tx);
    assert_eq!(state.settings_page, None);
    assert!(rx.try_recv().is_err());
}

#[test]
fn wireless_rows_choose_the_default_phone_and_disconnect_it() {
    let (tx, rx) = mpsc::channel();
    let mut state = UiState {
        screen: Screen::Settings,
        core_connected: true,
        ..UiState::default()
    };
    state.snapshot.wireless.enabled = true;
    state.snapshot.bluetooth.phones = ["Pixel 10", "Pixel 8"]
        .into_iter()
        .zip(["64:9D:38:E1:B6:24", "A0:B1:C2:D3:E4:F5"])
        .map(|(name, address)| navbridge_common::BluetoothPhone {
            address: address.into(),
            name: name.into(),
        })
        .collect();
    let text = |state: &UiState, row| {
        let (label, value) = setting_text(state, row);
        format!("{label}: {value}")
    };
    open_settings_page(&mut state, SettingsPage::Wireless);
    // Any phone at first; a tap steps to each paired phone, then round.
    assert_eq!(text(&state, Setting::DefaultPhone), "Default phone: Any");
    assert_eq!(phone_message(&state), "Waiting for paired phone");
    let default = place(Setting::DefaultPhone);
    tap_setting(&mut state, default, 0, &tx);
    assert_eq!(
        text(&state, Setting::DefaultPhone),
        "Default phone: Pixel 10"
    );
    assert_eq!(phone_message(&state), "Waiting for Pixel 10");
    tap_setting(&mut state, default, 0, &tx);
    tap_setting(&mut state, default, 0, &tx);
    // Enter opens it, and Left steps back, from Any round to the last.
    let press = |state: &mut UiState, action| handle_key_event(state, action, true, false, &tx);
    press(&mut state, KeyAction::Select);
    assert!(state.settings_editing);
    press(&mut state, KeyAction::Left);
    press(&mut state, KeyAction::Select);
    let chosen: Vec<_> = rx
        .try_iter()
        .map(|command| match command {
            ClientCommand::SetDefaultPhone { address } => address,
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    let (pixel_10, pixel_8) = (
        Some("64:9D:38:E1:B6:24".to_string()),
        Some("A0:B1:C2:D3:E4:F5".to_string()),
    );
    assert_eq!(chosen, [pixel_10, pixel_8.clone(), None, pixel_8]);
    // Without a wireless session, Disconnect has nothing to end.
    let disconnect = place(Setting::Disconnect);
    assert_eq!(text(&state, Setting::Disconnect), "Disconnect: n/a");
    tap_setting(&mut state, disconnect, 0, &tx);
    assert!(rx.try_recv().is_err());
    // With one, Enter ends it at once, without opening the row...
    state.snapshot.projection.wireless = true;
    state.snapshot.projection.phone_name = "Pixel 10".into();
    assert_eq!(text(&state, Setting::Disconnect), "Disconnect: Pixel 10");
    state.settings_index = disconnect;
    press(&mut state, KeyAction::Select);
    assert!(!state.settings_editing);
    assert!(matches!(rx.try_recv(), Ok(ClientCommand::DisconnectPhone)));
    // ...and then the row calls the default phone again, as a tap does.
    state.snapshot.projection.wireless = false;
    assert_eq!(text(&state, Setting::Disconnect), "Connect: Pixel 8");
    assert_eq!(
        phone_message(&state),
        "Disconnected\nConnect in Settings calls the phone again"
    );
    tap_setting(&mut state, disconnect, 0, &tx);
    assert!(matches!(rx.try_recv(), Ok(ClientCommand::ConnectPhone)));
    assert_eq!(text(&state, Setting::Disconnect), "Disconnect: n/a");
    // Without the core, neither row does anything.
    state.core_connected = false;
    tap_setting(&mut state, default, 0, &tx);
    state.snapshot.bluetooth.paused = true;
    tap_setting(&mut state, disconnect, 0, &tx);
    assert!(rx.try_recv().is_err());
}

#[test]
fn each_settings_page_has_its_rows_in_the_keys_order() {
    let pages: Vec<_> = SETTINGS_PAGES
        .iter()
        .map(|&page| {
            let rows: Vec<_> = page.places().map(|i| SETTINGS[i]).collect();
            (page.title(), rows)
        })
        .collect();
    use Setting::*;
    assert_eq!(
        pages,
        [
            ("Application", vec![Theme, AspectRatio]),
            (
                "Wireless",
                vec![Hotspot, Password, DefaultPhone, Disconnect]
            ),
            ("Audio", vec![Volume, CallVolume, Microphone]),
            ("Video", vec![Dpi, Codec]),
            (
                "IBUS Integration",
                vec![AutoSwitch, Reverse, CarModel, CarClock]
            ),
        ]
    );
    // Every row is on the page it names, and on no other.
    for (place, &row) in SETTINGS.iter().enumerate() {
        let on: Vec<_> = SETTINGS_PAGES
            .iter()
            .filter(|page| page.places().contains(&place))
            .collect();
        assert_eq!(on, [&page(row)], "{row:?}");
    }
}

#[test]
fn the_automatic_switch_flips_at_once_for_the_cores_next_start() {
    let (tx, rx) = mpsc::channel();
    let mut state = UiState {
        screen: Screen::Settings,
        core_connected: true,
        ..UiState::default()
    };
    // Off unless chosen, as a switch on the IBUS Integration page.
    assert_eq!(page(Setting::AutoSwitch), SettingsPage::Ibus);
    assert_eq!(
        setting_text(&state, Setting::AutoSwitch).0,
        "Automatic switch"
    );
    assert_eq!(setting_switch(&state, Setting::AutoSwitch), Some(false));
    // A tap flips it, without opening the row.
    open_settings_page(&mut state, SettingsPage::Ibus);
    let row = place(Setting::AutoSwitch);
    tap_setting(&mut state, row, 0, &tx);
    assert_eq!(selected_setting(&state), Setting::AutoSwitch);
    assert!(!state.settings_editing, "a tap changes it at once");
    assert_eq!(setting_switch(&state, Setting::AutoSwitch), Some(true));
    // Enter flips it back, at once too.
    handle_key_event(&mut state, KeyAction::Select, true, false, &tx);
    assert!(!state.settings_editing);
    let sent: Vec<_> = rx
        .try_iter()
        .map(|command| match command {
            ClientCommand::SetAutoSwitch { enabled } => enabled,
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(sent, [true, false]);
    // The core's snapshot says what it keeps.
    state.snapshot.auto_switch = true;
    assert_eq!(setting_switch(&state, Setting::AutoSwitch), Some(true));
    // On a 4:3 panel too, the page's row has room for its whole label.
    state.set_aspect_ratio(navbridge_common::AspectRatio::FourThree);
    assert_eq!(
        setting_text(&state, Setting::AutoSwitch).0,
        "Automatic switch"
    );
    // Without the core, it does nothing.
    state.core_connected = false;
    tap_setting(&mut state, row, 0, &tx);
    assert!(rx.try_recv().is_err());
    // Only the hotspot's row and this one are switches.
    let switches: Vec<_> = SETTINGS
        .into_iter()
        .filter(|&row| setting_switch(&state, row).is_some())
        .collect();
    assert_eq!(switches, [Setting::Hotspot, Setting::AutoSwitch]);
}

#[test]
fn the_password_shows_when_the_core_sends_it_and_hides_at_once() {
    let (tx, rx) = mpsc::channel();
    let mut state = UiState {
        screen: Screen::Settings,
        core_connected: true,
        ..UiState::default()
    };
    let value = |state: &UiState| setting_text(state, Setting::Password);
    // Under the hotspot's switch, hidden.
    assert_eq!(page(Setting::Password), SettingsPage::Wireless);
    assert_eq!(value(&state), ("Password", "Hidden".into()));
    assert_eq!(setting_switch(&state, Setting::Password), None);
    // Enter asks the core for it, without opening the row; it stays hidden
    // until the core's snapshot has it.
    open_settings_page(&mut state, SettingsPage::Wireless);
    state.settings_index = place(Setting::Password);
    handle_key_event(&mut state, KeyAction::Select, true, false, &tx);
    assert!(!state.settings_editing);
    assert!(matches!(
        rx.try_recv(),
        Ok(ClientCommand::ShowWifiPassword { show: true })
    ));
    assert_eq!(value(&state).1, "Hidden");
    state.snapshot.wireless.show_password = true;
    assert_eq!(value(&state).1, "n/a", "no hotspot has started yet");
    state.snapshot.wireless.password = Some("Il1O0oK7mQ2pL9vR4tW8".into());
    assert_eq!(value(&state).1, "Il1O0oK7mQ2pL9vR4tW8");
    // A tap hides it again, at once.
    tap_setting(&mut state, place(Setting::Password), 0, &tx);
    assert!(!state.settings_editing, "a tap acts at once");
    assert!(matches!(
        rx.try_recv(),
        Ok(ClientCommand::ShowWifiPassword { show: false })
    ));
    assert_eq!(value(&state).1, "Hidden");
    assert_eq!(state.snapshot.wireless.password, None);
    // Without the core, it does nothing.
    state.core_connected = false;
    tap_setting(&mut state, place(Setting::Password), 0, &tx);
    handle_key_event(&mut state, KeyAction::Select, true, false, &tx);
    assert!(rx.try_recv().is_err());
}

#[test]
fn set_car_clock_acts_at_once_with_the_board_and_a_synchronized_clock() {
    let (tx, rx) = mpsc::channel();
    let mut state = UiState {
        screen: Screen::Settings,
        core_connected: true,
        ..UiState::default()
    };
    // Below the automatic switch, on the IBUS Integration page.
    assert_eq!(page(Setting::CarClock), SettingsPage::Ibus);
    open_settings_page(&mut state, SettingsPage::Ibus);
    let row = place(Setting::CarClock);
    // Without the board, there is no car to give the time.
    assert_eq!(
        setting_text(&state, Setting::CarClock),
        ("Set car clock", "n/a".into())
    );
    tap_setting(&mut state, row, 0, &tx);
    assert!(rx.try_recv().is_err());
    // Nor while the Pi's clock is not synchronized.
    state.snapshot.vehicle.interface = true;
    assert_eq!(setting_text(&state, Setting::CarClock).1, "Not synced");
    tap_setting(&mut state, row, 0, &tx);
    assert!(rx.try_recv().is_err());
    // Ready, it shows the time it gives, and a tap gives it at once.
    state.snapshot.clock_synced = true;
    let shape: String = setting_text(&state, Setting::CarClock)
        .1
        .chars()
        .map(|c| if c.is_ascii_digit() { '9' } else { c })
        .collect();
    assert_eq!(shape, "99:99");
    tap_setting(&mut state, row, 0, &tx);
    assert!(matches!(rx.try_recv(), Ok(ClientCommand::SetCarClock)));
    assert_eq!(selected_setting(&state), Setting::CarClock);
    assert!(!state.settings_editing, "a tap acts at once");
    assert_eq!(setting_text(&state, Setting::CarClock).1, "Sent");
    // Enter too, without opening the row, once per press.
    handle_key_event(&mut state, KeyAction::Select, true, false, &tx);
    handle_key_event(&mut state, KeyAction::Select, true, true, &tx);
    assert!(!state.settings_editing);
    assert!(matches!(rx.try_recv(), Ok(ClientCommand::SetCarClock)));
    assert!(rx.try_recv().is_err(), "a held key set it twice");
    // "Sent" for a moment only.
    state.car_clock_sent = Some(Instant::now() - std::time::Duration::from_secs(5));
    assert_ne!(setting_text(&state, Setting::CarClock).1, "Sent");
    // Without the core, nothing.
    state.core_connected = false;
    tap_setting(&mut state, row, 0, &tx);
    assert!(rx.try_recv().is_err());
}

#[test]
fn reverse_gear_covers_every_screen_and_takes_its_keys() {
    let (tx, rx) = mpsc::channel();
    let mut state = UiState {
        screen: Screen::Settings,
        core_connected: true,
        ..UiState::default()
    };
    state.snapshot.vehicle.reverse = Some(true);
    // With Settings' Reverse on None, the screen stays as it is.
    assert!(!reversing(&state));
    state.snapshot.reverse_view = ReverseView::Pdc;
    assert!(reversing(&state));
    let press = |state: &mut UiState, action| handle_action(state, action, &tx);
    // The screen beneath takes no keys...
    press(&mut state, KeyAction::Right);
    press(&mut state, KeyAction::Select);
    press(&mut state, KeyAction::Back);
    assert_eq!(
        (state.screen, state.settings_page, settings_choice(&state)),
        (Screen::Settings, None, 0)
    );
    assert!(rx.try_recv().is_err());
    // ...while day and night mode still switch from anywhere.
    press(&mut state, KeyAction::NightMode(true));
    assert!(matches!(
        rx.try_recv(),
        Ok(ClientCommand::SetNightMode { enabled: true })
    ));
    // Out of reverse, or without the core to say so, the screen is back.
    state.snapshot.vehicle.reverse = Some(false);
    assert!(!reversing(&state));
    press(&mut state, KeyAction::Right);
    assert_eq!(settings_choice(&state), 1);
    state.snapshot.vehicle.reverse = Some(true);
    state.core_connected = false;
    assert!(!reversing(&state));
}

#[test]
fn car_steps_through_the_listed_models_and_default() {
    use navbridge_common::CarModel;
    let (tx, rx) = mpsc::channel();
    let mut state = UiState {
        screen: Screen::Settings,
        core_connected: true,
        ..UiState::default()
    };
    // Below Reverse, on the IBUS Integration page; Default at first.
    assert_eq!(page(Setting::CarModel), SettingsPage::Ibus);
    assert_eq!(
        setting_text(&state, Setting::CarModel),
        ("Car", "Default".into())
    );
    open_settings_page(&mut state, SettingsPage::Ibus);
    let row = place(Setting::CarModel);
    assert_eq!(row, place(Setting::Reverse) + 1);
    // A tap steps on at once.
    tap_setting(&mut state, row, 0, &tx);
    assert!(!state.settings_editing, "a tap changes it at once");
    assert_eq!(setting_text(&state, Setting::CarModel).1, "E85");
    // Enter opens it; then Right steps on, round to Default, and Left back.
    let press = |state: &mut UiState, action| handle_key_event(state, action, true, false, &tx);
    press(&mut state, KeyAction::Select);
    assert!(state.settings_editing);
    for _ in 0..6 {
        press(&mut state, KeyAction::Right);
    }
    press(&mut state, KeyAction::Left);
    let chosen: Vec<_> = rx
        .try_iter()
        .map(|command| match command {
            ClientCommand::SetCarModel { model } => model,
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(
        chosen,
        [
            CarModel::E85,
            CarModel::E86,
            CarModel::E46,
            CarModel::E38,
            CarModel::E39,
            CarModel::E83,
            CarModel::Default,
            CarModel::E83
        ]
    );
    assert_eq!(setting_text(&state, Setting::CarModel).1, "E83");
    // Without the core, it does nothing.
    state.core_connected = false;
    tap_setting(&mut state, row, 0, &tx);
    assert!(rx.try_recv().is_err());
}

#[test]
fn reverse_steps_through_none_camera_and_pdc() {
    let (tx, rx) = mpsc::channel();
    let mut state = UiState {
        screen: Screen::Settings,
        core_connected: true,
        ..UiState::default()
    };
    // Between the automatic switch and Set car clock; None at first.
    assert_eq!(page(Setting::Reverse), SettingsPage::Ibus);
    assert_eq!(
        setting_text(&state, Setting::Reverse),
        ("Reverse", "None".into())
    );
    open_settings_page(&mut state, SettingsPage::Ibus);
    let row = place(Setting::Reverse);
    // A tap steps on at once.
    tap_setting(&mut state, row, 0, &tx);
    assert_eq!(selected_setting(&state), Setting::Reverse);
    assert!(!state.settings_editing, "a tap changes it at once");
    assert_eq!(setting_text(&state, Setting::Reverse).1, "Camera");
    // Enter opens it; then Right steps on and Left back, round the ends.
    let press = |state: &mut UiState, action| handle_key_event(state, action, true, false, &tx);
    press(&mut state, KeyAction::Select);
    assert!(state.settings_editing);
    press(&mut state, KeyAction::Right);
    assert_eq!(setting_text(&state, Setting::Reverse).1, "PDC");
    press(&mut state, KeyAction::Right);
    press(&mut state, KeyAction::Left);
    assert!(!repeats(&state, KeyAction::Left));
    let chosen: Vec<_> = rx
        .try_iter()
        .map(|command| match command {
            ClientCommand::SetReverseView { view } => view,
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(
        chosen,
        [
            ReverseView::Camera,
            ReverseView::Pdc,
            ReverseView::None,
            ReverseView::Pdc
        ]
    );
    // Without the core, it does nothing.
    state.core_connected = false;
    tap_setting(&mut state, row, 0, &tx);
    assert!(rx.try_recv().is_err());
}

#[test]
fn the_theme_steps_through_amber_blue_and_green_and_outlasts_the_core() {
    use navbridge_common::Theme::{Amber, Blue, Green};
    let (tx, rx) = mpsc::channel();
    let mut state = UiState {
        screen: Screen::Settings,
        core_connected: true,
        ..UiState::default()
    };
    // The Application page's first row.
    assert_eq!(page(Setting::Theme), SettingsPage::Application);
    assert_eq!(setting_text(&state, Setting::Theme).1, "Amber");
    open_settings_page(&mut state, SettingsPage::Application);
    tap_setting(&mut state, place(Setting::Theme), 0, &tx);
    assert_eq!(selected_setting(&state), Setting::Theme);
    assert!(!state.settings_editing, "a tap changes it at once");
    // Enter opens it; then Right steps on and Left back, round the ends.
    let press = |state: &mut UiState, action| handle_key_event(state, action, true, false, &tx);
    press(&mut state, KeyAction::Select);
    assert!(state.settings_editing);
    press(&mut state, KeyAction::Right);
    press(&mut state, KeyAction::Right);
    press(&mut state, KeyAction::Left);
    let chosen: Vec<_> = rx
        .try_iter()
        .map(|command| match command {
            ClientCommand::SetTheme { theme } => theme,
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(chosen, [Blue, Green, Amber, Green]);
    assert_eq!(setting_text(&state, Setting::Theme).1, "Green");
    // The colours stay while the core is away.
    state.disconnect_projection();
    assert_eq!(state.snapshot.theme, Green);
}

#[test]
fn the_aspect_ratio_switches_the_layout_and_the_frames_at_once() {
    use navbridge_common::AspectRatio::{FourThree, Wide};
    let (tx, rx) = mpsc::channel();
    let mut state = UiState {
        screen: Screen::Settings,
        core_connected: true,
        ..UiState::default()
    };
    let sent = |rx: &mpsc::Receiver<ClientCommand>| -> (u32, u32, navbridge_common::AspectRatio) {
        match (rx.try_recv(), rx.try_recv(), rx.try_recv()) {
            (
                Ok(ClientCommand::SetFrameSize { width, height }),
                Ok(ClientCommand::SetAspectRatio { aspect_ratio }),
                Err(_),
            ) => (width, height, aspect_ratio),
            other => panic!("unexpected {other:?}"),
        }
    };
    assert_eq!(page(Setting::AspectRatio), SettingsPage::Application);
    open_settings_page(&mut state, SettingsPage::Application);
    let text = |state: &UiState| setting_text(state, Setting::AspectRatio);
    assert_eq!(text(&state), ("Aspect ratio", "16:9".into()));
    // A tap switches it at once, and the touches follow.
    tap_setting(&mut state, place(Setting::AspectRatio), 0, &tx);
    assert_eq!(selected_setting(&state), Setting::AspectRatio);
    assert!(!state.settings_editing, "a tap changes it at once");
    assert_eq!(sent(&rx), (320, 240, FourThree));
    assert_eq!(text(&state).1, "4:3");
    assert_eq!(state.ui_width(), 320);
    // Enter opens it; then Left or Right switches it, once for a held key.
    let press = |state: &mut UiState, action, repeat| {
        handle_key_event(state, action, true, repeat, &tx);
    };
    press(&mut state, KeyAction::Select, false);
    assert!(state.settings_editing);
    press(&mut state, KeyAction::Right, false);
    assert_eq!(sent(&rx), (400, 240, Wide));
    press(&mut state, KeyAction::Right, true);
    assert!(rx.try_recv().is_err(), "a held key switched it again");
    press(&mut state, KeyAction::Left, false);
    assert_eq!(sent(&rx), (320, 240, FourThree));
    press(&mut state, KeyAction::Back, false);
    // Drawn twice as large, it stays twice as large.
    let mut double = UiState {
        frame_size: (800, 480),
        ..UiState::default()
    };
    double.set_aspect_ratio(FourThree);
    assert_eq!(
        (double.frame_size, double.aspect_ratio()),
        ((640, 480), FourThree)
    );
    double.set_aspect_ratio(Wide);
    assert_eq!(
        (double.frame_size, double.aspect_ratio()),
        ((800, 480), Wide)
    );
    // It waits for a core to keep the choice.
    state.core_connected = false;
    tap_setting(&mut state, place(Setting::AspectRatio), 0, &tx);
    assert_eq!(state.frame_size, (320, 240));
    assert!(rx.try_recv().is_err());
}

#[test]
fn the_cores_hello_brings_the_shape_settings_chose_over_frontend_toml() {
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
        state.screen = Screen::Menu;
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
    state.screen = Screen::Menu;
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
    // A finger still down when Escape leaves is lifted first.
    touch_projection(&mut state, 0, 10.0, 10.0, &tx);
    assert_eq!(touch(&rx), Some((TouchKind::Down, 20, 20)));
    handle_key_event(&mut state, KeyAction::Home, true, false, &tx);
    assert_eq!(touch(&rx), Some((TouchKind::Up, 20, 20)));
    assert!(matches!(rx.try_recv(), Ok(ClientCommand::HideProjection)));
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
fn the_gnss_and_system_pages_write_out_the_cores_readings() {
    let mut gnss = GnssSnapshot::default();
    assert_eq!(
        gnss_rows(&gnss),
        ["", "Connecting to GPSD", "", "", "", "", "", ""].map(String::from)
    );
    gnss = GnssSnapshot {
        receiver: Some("u-blox (ttyACM1)".into()),
        status: GnssStatus::Fix3d,
        satellites: Some(Satellites {
            used: 9,
            visible: 14,
        }),
        position: Some(Position {
            latitude: 48.858372,
            longitude: 2.294481,
        }),
        altitude_m: Some(35.04),
        speed_kmh: Some(36.0),
        hdop: Some(0.87),
        utc: Some("2026-09-20T12:05:31.000Z".into()),
    };
    assert_eq!(
        gnss_rows(&gnss),
        [
            "u-blox (ttyACM1)",
            "Connected / 3D fix",
            "9 / 14",
            "48.85837, 2.29448",
            "35.0 m",
            "36.0 km/h",
            "0.9",
            "2026-09-20 12:05:31.000",
        ]
        .map(String::from)
    );
    assert_eq!(
        memory_text(MemoryUsage {
            used_kib: 2_097_152,
            total_kib: 8_388_608
        }),
        "25% (2.0/8.0 GiB)"
    );
    assert_eq!(or_na(None), "n/a");
}

#[test]
fn status_lights_follow_bluetooth_the_hotspot_and_the_gnss_fix() {
    let mut snapshot = AppSnapshot::default();
    assert_eq!(
        status_lights(&snapshot),
        (LedState::Off, LedState::Off, LedState::Off)
    );
    snapshot.bluetooth.ready = true;
    snapshot.wireless.hotspot = true;
    // A receiver without a fix is orange.
    snapshot.gnss.receiver = Some("u-blox (ttyACM1)".into());
    assert_eq!(
        status_lights(&snapshot),
        (LedState::On, LedState::On, LedState::Waiting)
    );
    snapshot.gnss.position = Some(Position {
        latitude: 48.85837,
        longitude: 2.29448,
    });
    assert_eq!(status_lights(&snapshot).2, LedState::On);
    let clock = clock_text();
    assert!(clock.len() == 5 && clock.as_bytes()[2] == b':', "{clock}");
    // The menu shows the time only while the Pi's clock is synchronized.
    assert_eq!(
        menu_clock().is_empty(),
        !navbridge_common::clock_synced(),
        "{:?}",
        menu_clock()
    );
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
    // A car button acts as its key: the knob press opens the chosen tile.
    let (tx, _rx) = mpsc::channel();
    let mut state = UiState::default();
    handle_key_event(&mut state, Select.into(), true, false, &tx);
    assert_eq!(state.screen, Screen::Phone);
}

#[test]
fn keyboard_config_keeps_backspace_in_phone_and_escape_in_host() {
    let config: KeyboardConfig =
        toml::from_str(include_str!("../../../../config/keyboard.toml")).unwrap();
    let keymap = KeyMap::new(&config).unwrap();
    for (key, action) in [
        (slint::platform::Key::Backspace, KeyAction::Back),
        (slint::platform::Key::Escape, KeyAction::Home),
        (slint::platform::Key::Home, KeyAction::Home),
        (slint::platform::Key::Return, KeyAction::Select),
    ] {
        let text: slint::SharedString = key.into();
        assert_eq!(keymap.action_for(text.as_str()), Some(action));
    }
}
