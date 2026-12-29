use std::{
    fs::{self, File},
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd},
};

use super::protocol::*;
use super::*;
use navbridge_common::{Changer, PdcDistances};

/// protocol.md's Example, as it is there: `>` from the app, `<` from the
/// board.
const EXAMPLE: &str = "\
> HELLO 1
< OK HELLO proto=1 fw=v0.5 board=cm4 caps=pdc,clock,menu,changer,monitor
< EVT IGN state=on
< EVT SPEED kmh=0 rpm=800
< EVT TEMP outside=7 coolant=85
< EVT OBC range=420 consumption=-
< EVT SENSORS handbrake=on reverse=off
< EVT LIGHTS parking=on low=on high=off
< EVT PDC state=off fl=- flc=- frc=- fr=- rl=- rlc=- rrc=- rr=-
< EVT RGB source=nav
< EVT CHANGER state=on play=on
> RGB RPI
< OK RGB source=rpi
< EVT RGB source=rpi
> PDC ON
< OK PDC state=on
< EVT PDC state=on fl=- flc=- frc=- fr=- rl=- rlc=- rrc=- rr=-
> TIME 2026-11-26 19:45:30
< OK TIME at=2026-11-26T19:46 wait=30
< EVT BTN name=knob_right phase=press steps=2
< EVT SENSORS handbrake=off reverse=on
< EVT PDC state=asking fl=- flc=- frc=- fr=- rl=- rlc=- rrc=- rr=-
< EVT PDC state=asking fl=255 flc=255 frc=255 fr=255 rl=62 rlc=48 rrc=51 rr=90
< EVT CLOCK result=sent at=2026-11-26T19:46
> MENU ON
< OK MENU state=on
< EVT MENU_GET section=AUDIO
> MENU VALUE CALLS +3 dB
< OK MENU
> PDC MAYBE
< ERR PDC syntax
";

/// The example's lines from the board.
fn from_board() -> Vec<&'static str> {
    EXAMPLE
        .lines()
        .filter_map(|line| line.strip_prefix("< "))
        .collect()
}

/// The event an "EVT" line says.
fn event_of(line: &str) -> Option<Event> {
    match parse(line) {
        Line::Event { topic, fields } => event(topic, &fields),
        other => panic!("{line:?} is not an event: {other:?}"),
    }
}

/// The PDC's answer in the example: the front sees nothing.
const EXAMPLE_PDC: PdcDistances = PdcDistances {
    front: [255, 255, 255, 255],
    rear: [62, 48, 51, 90],
};

#[test]
fn the_examples_replies_are_read() {
    let lines = from_board();
    let Line::Ok { command, fields } = parse(lines[0]) else {
        panic!("{:?}", lines[0]);
    };
    assert_eq!(command, "HELLO");
    assert_eq!(
        Hello::new(&fields),
        Hello {
            protocol: Some(1),
            firmware: Some("v0.5"),
            board: Some("cm4"),
            caps: Caps {
                pdc: true,
                clock: true,
                menu: true,
                changer: true,
                monitor: true,
            },
        }
    );
    let replies: Vec<_> = lines
        .iter()
        .filter_map(|line| match parse(line) {
            Line::Ok { command, fields } => {
                Some((command, None, fields.get("source").or(fields.get("state"))))
            }
            Line::Err { command, code, .. } => Some((command, Some(code), None)),
            _ => None,
        })
        .collect();
    assert_eq!(
        replies,
        [
            ("HELLO", None, None),
            ("RGB", None, Some("rpi")),
            ("PDC", None, Some("on")),
            ("TIME", None, None),
            ("MENU", None, Some("on")),
            ("MENU", None, None),
            ("PDC", Some("syntax"), None),
        ]
    );
    let Line::Ok { fields, .. } = parse("OK TIME at=2026-11-26T19:46 wait=30") else {
        panic!();
    };
    assert_eq!(
        (fields.get("at"), fields.get("wait")),
        (Some("2026-11-26T19:46"), Some("30"))
    );
}

#[test]
fn the_examples_events_are_read() {
    let events: Vec<_> = from_board()
        .into_iter()
        .filter(|line| line.starts_with("EVT "))
        .map(event_of)
        .collect();
    let pdc = |state, distances| {
        Some(Event::Pdc {
            state: Some(state),
            distances,
        })
    };
    assert_eq!(
        events,
        [
            Some(Event::Ignition(Some(Ignition::On))),
            Some(Event::Speed {
                kmh: Some(0),
                rpm: Some(800)
            }),
            Some(Event::Temperatures {
                outside: Some(7),
                coolant: Some(85)
            }),
            Some(Event::Obc {
                range_km: Some(420),
                consumption_dl: None
            }),
            Some(Event::Sensors {
                handbrake: Some(true),
                reverse: Some(false)
            }),
            Some(Event::Lights {
                low_beam: Some(true)
            }),
            pdc(PdcState::Off, None),
            Some(Event::Picture(Some(Picture::Navigation))),
            Some(Event::Changer(Some(Changer::Emulated))),
            Some(Event::Picture(Some(Picture::Pi))),
            pdc(PdcState::On, None),
            Some(Event::Button(Press {
                button: Button::KnobRight,
                phase: Phase::Press,
                steps: 2
            })),
            Some(Event::Sensors {
                handbrake: Some(false),
                reverse: Some(true)
            }),
            pdc(PdcState::Asking, None),
            pdc(PdcState::Asking, Some(EXAMPLE_PDC)),
            Some(Event::Clock {
                result: Some(ClockResult::Sent),
                at: Some("2026-11-26T19:46".into())
            }),
            Some(Event::MenuGet {
                section: "AUDIO".into()
            }),
        ]
    );
}

#[test]
fn the_menus_events_and_text_fields_are_read() {
    assert_eq!(event_of("EVT MENU_OPEN"), Some(Event::MenuOpen));
    // The value is text: it runs to the end of the line.
    assert_eq!(
        event_of("EVT MENU_SET key=CALLS value=+3 dB"),
        Some(Event::MenuSet {
            key: "CALLS".into(),
            value: "+3 dB".into()
        })
    );
    // The text field is the last: what follows is part of it.
    let Line::Event { fields, .. } = parse("EVT MENU_SET value=16:9 key=FORMAT") else {
        panic!();
    };
    assert_eq!(
        (fields.get("value"), fields.get("key")),
        (Some("16:9 key=FORMAT"), None)
    );
    assert_eq!(event_of("EVT MENU_SET value=16:9 key=FORMAT"), None);
    assert_eq!(event_of("EVT MENU_SET key=CALLS"), None);
    let Line::Err {
        command,
        code,
        fields,
    } = parse("ERR MENU range text=no such key: COLOUR")
    else {
        panic!();
    };
    assert_eq!(
        (command, code, fields.get("text")),
        ("MENU", "range", Some("no such key: COLOUR"))
    );
    // Only the fields marked text run on.
    let Line::Event { fields, .. } = parse("EVT SPEED kmh=10 value=3 rpm=900") else {
        panic!();
    };
    assert_eq!(fields.get("rpm"), Some("900"));
}

#[test]
fn the_changer_says_whether_the_car_has_a_real_one() {
    for (state, changer) in [
        ("off", Some(Changer::Off)),
        ("wait", Some(Changer::Waiting)),
        ("on", Some(Changer::Emulated)),
        ("real", Some(Changer::Real)),
        ("broken", None),
    ] {
        assert_eq!(
            event_of(&format!("EVT CHANGER state={state} play=off")),
            Some(Event::Changer(changer))
        );
    }
}

#[test]
fn what_navbridge_does_not_know_is_skipped() {
    // Unknown topics, and buttons NavBridge has no name for.
    assert_eq!(event_of("EVT WIPERS state=on"), None);
    assert_eq!(event_of("EVT CHANGER_CMD cmd=next"), None);
    assert_eq!(event_of("EVT BTN name=telephone phase=press steps=1"), None);
    assert_eq!(event_of("EVT BTN name=menu phase=wiggle steps=1"), None);
    // Unknown fields, in any order, and words that are not fields.
    assert_eq!(
        event_of("EVT SPEED gear=3 rpm=900 stray kmh=12"),
        Some(Event::Speed {
            kmh: Some(12),
            rpm: Some(900)
        })
    );
    // Unknown choices, "-" and missing fields read as unknown.
    assert_eq!(event_of("EVT IGN state=sleep"), Some(Event::Ignition(None)));
    assert_eq!(event_of("EVT IGN state=-"), Some(Event::Ignition(None)));
    assert_eq!(event_of("EVT RGB source=hdmi"), Some(Event::Picture(None)));
    assert_eq!(
        event_of("EVT SENSORS handbrake=- reverse=maybe"),
        Some(Event::Sensors {
            handbrake: None,
            reverse: None
        })
    );
    assert_eq!(
        event_of("EVT TEMP outside=-12"),
        Some(Event::Temperatures {
            outside: Some(-12),
            coolant: None
        })
    );
    // A distance missing, or out of range, leaves them all unknown.
    assert_eq!(
        event_of("EVT PDC state=asking fl=1 flc=2 frc=3 fr=4 rl=5 rlc=6 rrc=7"),
        Some(Event::Pdc {
            state: Some(PdcState::Asking),
            distances: None
        })
    );
    assert_eq!(
        event_of("EVT PDC state=asking fl=1 flc=2 frc=3 fr=4 rl=5 rlc=6 rrc=7 rr=256"),
        Some(Event::Pdc {
            state: Some(PdcState::Asking),
            distances: None
        })
    );
    // A button's steps default to one.
    assert_eq!(
        event_of("EVT BTN name=wheel_rt phase=hold"),
        Some(Event::Button(Press {
            button: Button::WheelRt,
            phase: Phase::Hold,
            steps: 1
        }))
    );
    // Capabilities NavBridge does not know.
    assert_eq!(
        Caps::parse("pdc,teleport,clock"),
        Caps {
            pdc: true,
            clock: true,
            ..Caps::default()
        }
    );
    assert_eq!(Caps::parse(""), Caps::default());
}

#[test]
fn other_lines_are_told_apart() {
    assert_eq!(parse("DBG IBUS1 RX 7323494 8004BF110329"), Line::Debug);
    // Protocol 0's.
    assert_eq!(
        parse("ERROR unknown command"),
        Line::Other("ERROR unknown command")
    );
    assert_eq!(
        parse("IBUS1 RX 7323494 8004BF110329"),
        Line::Other("IBUS1 RX 7323494 8004BF110329")
    );
    assert_eq!(
        parse("VERSION NavBridge-CM4 v0.5"),
        Line::Other("VERSION NavBridge-CM4 v0.5")
    );
    // Too short to be what they start as.
    assert_eq!(parse("OK"), Line::Other("OK"));
    assert_eq!(parse("ERR PDC"), Line::Other("ERR PDC"));
    assert_eq!(parse("EVT"), Line::Other("EVT"));
    // The line's end is not part of it.
    assert_eq!(
        event_of("EVT IGN state=off\r"),
        Some(Event::Ignition(Some(Ignition::Off)))
    );
}

#[test]
fn every_button_name_is_core_tomls() {
    for (name, button) in [
        ("preset_1", Button::Preset1),
        ("preset_2", Button::Preset2),
        ("preset_3", Button::Preset3),
        ("preset_4", Button::Preset4),
        ("preset_5", Button::Preset5),
        ("preset_6", Button::Preset6),
        ("next", Button::Next),
        ("previous", Button::Previous),
        ("menu", Button::Menu),
        ("clock", Button::Clock),
        ("tape_direction", Button::TapeDirection),
        ("knob_press", Button::KnobPress),
        ("knob_left", Button::KnobLeft),
        ("knob_right", Button::KnobRight),
        ("wheel_next", Button::WheelNext),
        ("wheel_previous", Button::WheelPrevious),
        ("wheel_send_end", Button::WheelSendEnd),
        ("wheel_rt", Button::WheelRt),
    ] {
        assert_eq!(
            event_of(&format!("EVT BTN name={name} phase=release steps=1")),
            Some(Event::Button(Press {
                button,
                phase: Phase::Release,
                steps: 1
            })),
            "{name}"
        );
    }
}

#[test]
fn menu_values_fit_the_menu() {
    assert_eq!(menu_text("+3 dB"), "+3 dB");
    assert_eq!(menu_text(""), "-");
    assert_eq!(menu_text("  "), "-");
    assert_eq!(menu_text("52 °C"), "52 C");
    assert_eq!(menu_text("Raspberry Pi Compute Module 4"), "Raspberry Pi C");
}

#[test]
fn buttons_act_on_their_press_alone() {
    let bindings = BTreeMap::from([
        (Button::KnobPress, InputAction::Select),
        (Button::KnobRight, InputAction::Right),
    ]);
    let press = |button, phase, steps| Press {
        button,
        phase,
        steps,
    };
    let input = |action, pressed| ButtonInput { action, pressed };
    assert_eq!(
        inputs(press(Button::KnobPress, Phase::Press, 1), &bindings),
        [
            input(InputAction::Select, true),
            input(InputAction::Select, false)
        ]
    );
    // Held and released: nothing more.
    assert!(inputs(press(Button::KnobPress, Phase::Hold, 1), &bindings).is_empty());
    assert!(inputs(press(Button::KnobPress, Phase::Release, 1), &bindings).is_empty());
    // A detent each.
    assert_eq!(
        inputs(press(Button::KnobRight, Phase::Press, 2), &bindings).len(),
        4
    );
    // A button with nothing to do.
    assert!(inputs(press(Button::Clock, Phase::Press, 1), &bindings).is_empty());
}

#[test]
fn the_clocks_command_is_the_local_date_and_time() {
    // SAFETY: a tm of integers, all zero until set.
    let mut time: libc::tm = unsafe { std::mem::zeroed() };
    (time.tm_year, time.tm_mon, time.tm_mday) = (126, 10, 26);
    (time.tm_hour, time.tm_min, time.tm_sec) = (9, 5, 3);
    assert_eq!(clock_command(&time), "TIME 2026-11-26 09:05:03");
}

/// A state with a session open.
fn connected_state() -> State {
    let mut state = State::default();
    state.connected(&Hello {
        protocol: Some(PROTOCOL),
        firmware: None,
        board: None,
        caps: Caps::default(),
    });
    state
}

#[test]
fn readings_follow_the_board_and_hold_until_it_says_otherwise() {
    let now = Instant::now();
    let mut state = connected_state();
    assert_eq!(state.snapshot().status, "Connected");
    assert!(state.snapshot().interface);
    for line in from_board() {
        if let Line::Event { topic, fields } = parse(line) {
            if let Some(event) = event(topic, &fields) {
                state.reading(&event, now);
            }
        }
    }
    let v = state.snapshot();
    assert_eq!(v.ignition, Some(Ignition::On));
    assert_eq!((v.speed_kmh, v.rpm), (Some(0), Some(800)));
    assert_eq!((v.outside_c, v.coolant_c), (Some(7), Some(85)));
    assert_eq!((v.range_km, v.consumption_dl), (Some(420), None));
    assert_eq!(
        (v.handbrake, v.reverse, v.low_beam),
        (Some(false), Some(true), Some(true))
    );
    assert_eq!(v.pdc, Some(EXAMPLE_PDC));
    assert_eq!(v.picture, Some(Picture::Pi));
    // The same again changes nothing; a new value does.
    let speed = |kmh| Event::Speed {
        kmh: Some(kmh),
        rpm: Some(800),
    };
    assert!(!state.reading(&speed(0), now));
    assert!(state.reading(&speed(4), now));
    // Out of reverse: the board stops asking, and the distances go.
    state.reading(
        &Event::Pdc {
            state: Some(PdcState::On),
            distances: None,
        },
        now,
    );
    assert_eq!(state.snapshot().pdc, None);
    // With the ignition off, the engine is not running, whatever the
    // cluster last said.
    state.reading(&Event::Ignition(Some(Ignition::Off)), now);
    assert_eq!(
        (state.snapshot().speed_kmh, state.snapshot().rpm),
        (None, None)
    );
    assert_eq!(state.snapshot().coolant_c, Some(85));
    // Losing the interface forgets the car at once, but not the counts.
    state.events = 20;
    state.bad_lines = 1;
    state.closed("Interface lost".into());
    let v = state.snapshot();
    assert_eq!(v.status, "Interface lost");
    assert!(!v.interface);
    assert_eq!((v.ignition, v.coolant_c, v.picture), (None, None, None));
    assert_eq!((v.events, v.bad_lines), (20, 1));
}

#[test]
fn the_ignition_off_starts_the_shutdown_delay_and_coming_back_ends_it() {
    let start = Instant::now();
    let at = |seconds: u64| start + Duration::from_secs(seconds);
    let mut state = State {
        shutdown_delay: Some(Duration::from_secs(10)),
        ..connected_state()
    };
    let ignition = |position| Event::Ignition(Some(position));
    state.reading(&ignition(Ignition::On), at(0));
    assert_eq!(state.ignition_off_at, None);
    state.reading(&ignition(Ignition::Off), at(1));
    // Said again, as after a second HELLO, it still counts from the first.
    state.reading(&ignition(Ignition::Off), at(3));
    assert_eq!(state.ignition_off_at, Some(at(1)));
    // Unknown, or the interface going away, changes nothing.
    state.reading(&Event::Ignition(None), at(4));
    state.closed("Interface lost".into());
    assert_eq!(state.ignition_off_at, Some(at(1)));
    // Position 1, as for the radio, is not off.
    state.reading(&ignition(Ignition::Accessory), at(5));
    assert_eq!(state.ignition_off_at, None);
}

/// A pseudo-terminal, standing in for the board: its controlling side,
/// and the device the service opens.
fn pseudo_terminal() -> (File, PathBuf) {
    let (mut board, mut port) = (0, 0);
    // SAFETY: two out-pointers for the new descriptors; no name, settings
    // or window size.
    let opened = unsafe {
        libc::openpty(
            &mut board,
            &mut port,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    assert_eq!(opened, 0, "{}", io::Error::last_os_error());
    let device = fs::read_link(format!("/proc/self/fd/{port}")).unwrap();
    // SAFETY: both descriptors were just opened, and are owned here.
    let (board, port) = unsafe { (File::from_raw_fd(board), File::from_raw_fd(port)) };
    // The service opens the device by its name, as it opens the board's.
    drop(port);
    (board, device)
}

/// Whether the service has sent the board something, waiting up to `limit`.
/// Until the service opens the device, the board's side reads as hung up,
/// with nothing to read.
fn readable(board: &File, limit: Duration) -> bool {
    let mut fd = libc::pollfd {
        fd: board.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one pollfd, for the board side's open descriptor.
    let ready = unsafe { libc::poll(&mut fd, 1, limit.as_millis() as libc::c_int) };
    ready > 0 && fd.revents & libc::POLLIN != 0
}

/// The lines the service sent the board, waiting up to 2 seconds for
/// `count` of them.
fn sent_to_board(board: &mut File, count: usize) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut text = String::new();
    while text.matches('\n').count() < count {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "only {text:?}");
        if readable(board, left) {
            let mut bytes = [0u8; 256];
            let n = board.read(&mut bytes).unwrap();
            text.push_str(&String::from_utf8_lossy(&bytes[..n]));
        } else {
            thread::sleep(Duration::from_millis(10));
        }
    }
    text.lines().map(str::to_owned).collect()
}

fn nothing_sent_to_board(board: &mut File) {
    if readable(board, Duration::from_millis(300)) {
        let mut bytes = [0u8; 256];
        let n = board.read(&mut bytes).unwrap();
        panic!("sent {:?}", String::from_utf8_lossy(&bytes[..n]));
    }
}

fn wait_for(ibus: &IbusService, done: impl Fn(&VehicleSnapshot) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done(&ibus.snapshot()) {
        assert!(Instant::now() < deadline, "stuck at {:?}", ibus.snapshot());
        thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_heard(ibus: &IbusService, done: impl Fn(&Heard) -> bool) -> Heard {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut heard = Heard::default();
    while !done(&heard) {
        assert!(Instant::now() < deadline, "only {heard:?}");
        let more = ibus.take();
        heard.inputs.extend(more.inputs);
        heard.menu.extend(more.menu);
        heard.changed |= more.changed;
        thread::sleep(Duration::from_millis(20));
    }
    heard
}

/// The service, on a board that says "HELLO" opens a session with `caps`.
fn start_on_board(config: IbusConfig, caps: &str) -> (File, IbusService) {
    let (mut board, device) = pseudo_terminal();
    let ibus = IbusService::start(IbusConfig {
        enabled: true,
        device: device.display().to_string(),
        ..config
    });
    assert_eq!(sent_to_board(&mut board, 1), ["HELLO 1"]);
    assert_eq!(ibus.snapshot().status, WAITING);
    board
        .write_all(format!("OK HELLO proto=1 fw=v0.5 board=cm4 caps={caps}\n").as_bytes())
        .unwrap();
    wait_for(&ibus, |v| v.interface);
    (board, ibus)
}

#[test]
fn a_session_starts_with_hello_and_then_navbridges_settings() {
    let (mut board, device) = pseudo_terminal();
    let ibus = IbusService::start(IbusConfig {
        enabled: true,
        device: device.display().to_string(),
        auto_switch: true,
        ..IbusConfig::default()
    });
    // The reverse view is the PDC, before the port opens.
    ibus.set_pdc(true);
    assert_eq!(sent_to_board(&mut board, 1), ["HELLO 1"]);
    // Nothing more until the board replies, as from a protocol 0 firmware.
    nothing_sent_to_board(&mut board);
    assert!(!ibus.snapshot().interface);
    assert!(!ibus.set_car_clock());
    board
        .write_all(
            b"OK HELLO proto=1 fw=v0.5 board=cm4 caps=pdc,clock,menu,changer,monitor,warp\r\n",
        )
        .unwrap();
    assert_eq!(
        sent_to_board(&mut board, 3),
        ["PDC ON", "MENU ON", "RGB RPI"]
    );
    // Then the board's state topics, which the snapshot shows at once.
    for line in [
        "OK PDC state=on",
        "OK MENU state=on",
        "EVT IGN state=on",
        "EVT CHANGER state=real play=off",
        "EVT RGB source=nav",
        "OK RGB source=rpi",
        "EVT RGB source=rpi",
    ] {
        board.write_all(format!("{line}\n").as_bytes()).unwrap();
    }
    wait_for(&ibus, |v| v.picture == Some(Picture::Pi));
    let v = ibus.snapshot();
    assert_eq!(v.status, "Connected");
    assert_eq!(
        (v.ignition, v.changer, v.events, v.bad_lines),
        (Some(Ignition::On), Some(Changer::Real), 4, 0)
    );
    assert!(ibus.take().changed);
    nothing_sent_to_board(&mut board);
}

#[test]
fn without_a_capability_its_commands_are_not_sent() {
    let (mut board, ibus) = start_on_board(IbusConfig::default(), "changer");
    ibus.set_pdc(true);
    ibus.menu_value("CALLS", "+3 dB");
    assert!(!ibus.set_car_clock());
    nothing_sent_to_board(&mut board);
}

#[test]
fn for_an_update_the_board_starts_its_bootloader_and_then_a_new_session() {
    let (mut board, ibus) = start_on_board(IbusConfig::default(), "changer");
    assert_eq!(ibus.snapshot().firmware.as_deref(), Some("v0.5"));
    board.write_all(b"EVT RGB source=rpi\n").unwrap();
    wait_for(&ibus, |v| v.picture == Some(Picture::Pi));
    ibus.start_bootloader();
    assert_eq!(sent_to_board(&mut board, 1), ["DFU"]);
    // The firmware's plain reply to it.
    board.write_all(b"DFU OK\n").unwrap();
    nothing_sent_to_board(&mut board);
}

#[test]
fn another_boards_microcontroller_is_not_updated() {
    let (mut board, device) = pseudo_terminal();
    let ibus = IbusService::start(IbusConfig {
        enabled: true,
        device: device.display().to_string(),
        ..IbusConfig::default()
    });
    assert_eq!(sent_to_board(&mut board, 1), ["HELLO 1"]);
    board
        .write_all(b"OK HELLO proto=1 fw=v0.5 board=other caps=changer\n")
        .unwrap();
    wait_for(&ibus, |v| v.interface);
    assert_eq!(ibus.snapshot().firmware, None);
    ibus.start_bootloader();
    nothing_sent_to_board(&mut board);
}

#[test]
fn a_firmware_from_before_protocol_1_is_too_old() {
    let (mut board, device) = pseudo_terminal();
    let ibus = IbusService::start(IbusConfig {
        enabled: true,
        device: device.display().to_string(),
        auto_switch: true,
        ..IbusConfig::default()
    });
    ibus.set_pdc(true);
    assert_eq!(sent_to_board(&mut board, 1), ["HELLO 1"]);
    // Its frames, its reply, and the picture as it said it.
    board
        .write_all(b"IBUS1 RX 1 8004BF110329\r\nERROR unknown command\r\nRGB NAV\r\nIBUS1 RX 2 8004BF11002A\r\n")
        .unwrap();
    wait_for(&ibus, |v| v.status == TOO_OLD);
    let v = ibus.snapshot();
    assert!(!v.interface);
    assert_eq!((v.ignition, v.events, v.bad_lines), (None, 0, 0));
    // Nothing more is asked of it, and the ignition it reports is not read.
    nothing_sent_to_board(&mut board);
    assert!(!ibus.set_car_clock());
    assert!(!ibus.shutdown_due());
}

#[test]
fn a_firmware_speaking_another_protocol_says_which() {
    let (mut board, device) = pseudo_terminal();
    let ibus = IbusService::start(IbusConfig {
        enabled: true,
        device: device.display().to_string(),
        ..IbusConfig::default()
    });
    assert_eq!(sent_to_board(&mut board, 1), ["HELLO 1"]);
    board.write_all(b"ERR HELLO version proto=2\n").unwrap();
    wait_for(&ibus, |v| v.status == "MCU firmware speaks protocol 2");
    nothing_sent_to_board(&mut board);
}

#[test]
fn buttons_reach_the_ui_through_core_tomls_bindings() {
    let (mut board, ibus) = start_on_board(IbusConfig::default(), "menu");
    assert_eq!(sent_to_board(&mut board, 1), ["MENU ON"]);
    // The knob pressed, held and let go; turned two detents to the left; a
    // button NavBridge does not know, and one with nothing to do, as CLOCK
    // by default.
    board
        .write_all(
            b"OK MENU state=on\n\
              EVT BTN name=knob_press phase=press steps=1\n\
              EVT BTN name=knob_press phase=hold steps=1\n\
              EVT BTN name=knob_press phase=release steps=1\n\
              EVT BTN name=telephone phase=press steps=1\n\
              EVT BTN name=clock phase=press steps=1\n\
              EVT BTN name=knob_left phase=press steps=2\n",
        )
        .unwrap();
    let heard = wait_for_heard(&ibus, |heard| heard.inputs.len() == 6);
    let presses = heard
        .inputs
        .iter()
        .filter(|input| input.pressed)
        .map(|input| input.action)
        .collect::<Vec<_>>();
    assert_eq!(
        presses,
        [InputAction::Select, InputAction::Left, InputAction::Left]
    );
    assert!(!heard.changed, "a button is not a reading");
    assert_eq!(ibus.snapshot().bad_lines, 0);
}

#[test]
fn the_menu_asks_and_navbridge_answers() {
    let (mut board, ibus) = start_on_board(IbusConfig::default(), "menu");
    assert_eq!(sent_to_board(&mut board, 1), ["MENU ON"]);
    board
        .write_all(
            b"OK MENU state=on\n\
              EVT MENU_OPEN\n\
              EVT MENU_GET section=AUDIO\n\
              EVT MENU_SET key=CALLS value=+4 dB\n",
        )
        .unwrap();
    let heard = wait_for_heard(&ibus, |heard| heard.menu.len() == 3);
    assert_eq!(
        heard.menu,
        [
            MenuRequest::Open,
            MenuRequest::Get {
                section: "AUDIO".into()
            },
            MenuRequest::Set {
                key: "CALLS".into(),
                value: "+4 dB".into()
            },
        ]
    );
    ibus.menu_value("CALLS", "+4 dB");
    ibus.menu_value("MIC", "");
    assert_eq!(
        sent_to_board(&mut board, 2),
        ["MENU VALUE CALLS +4 dB", "MENU VALUE MIC -"]
    );
    // A phone asks for the car's own screen.
    ibus.show_navigation();
    assert_eq!(sent_to_board(&mut board, 1), ["RGB NAV"]);
    // A value the board refuses is logged, and nothing is out of step.
    board
        .write_all(b"OK MENU\nERR MENU range\nEVT IGN state=acc\n")
        .unwrap();
    wait_for(&ibus, |v| v.ignition == Some(Ignition::Accessory));
    assert_eq!(ibus.snapshot().bad_lines, 0);
}

#[test]
fn a_firmware_from_before_ui_size_gets_it_as_dpi() {
    let (mut board, ibus) = start_on_board(IbusConfig::default(), "menu");
    assert_eq!(sent_to_board(&mut board, 1), ["MENU ON"]);
    board.write_all(b"OK MENU state=on\n").unwrap();
    ibus.menu_value("UI_SIZE", "Normal");
    ibus.menu_value("CODEC", "AUTO");
    assert_eq!(
        sent_to_board(&mut board, 2),
        ["MENU VALUE UI_SIZE Normal", "MENU VALUE CODEC AUTO"]
    );
    // It does not know the key: the value goes again by the old one.
    board.write_all(b"ERR MENU range\nOK MENU\n").unwrap();
    assert_eq!(sent_to_board(&mut board, 1), ["MENU VALUE DPI Normal"]);
    // Its press comes as the new key, and the answer goes by the old.
    board
        .write_all(b"OK MENU\nEVT MENU_SET key=DPI value=Next\n")
        .unwrap();
    let heard = wait_for_heard(&ibus, |heard| heard.menu.len() == 1);
    assert_eq!(
        heard.menu,
        [MenuRequest::Set {
            key: "UI_SIZE".into(),
            value: "Next".into()
        }]
    );
    ibus.menu_value("UI_SIZE", "Small");
    assert_eq!(sent_to_board(&mut board, 1), ["MENU VALUE DPI Small"]);
    // The old one refused too: the next value tries the new one again.
    board
        .write_all(b"ERR MENU range\nEVT IGN state=acc\n")
        .unwrap();
    wait_for(&ibus, |v| v.ignition == Some(Ignition::Accessory));
    ibus.menu_value("UI_SIZE", "Small");
    assert_eq!(sent_to_board(&mut board, 1), ["MENU VALUE UI_SIZE Small"]);
}

#[test]
fn the_cars_clock_is_set_only_while_the_board_can() {
    // Off in core.toml, there is no board to ask.
    let off = IbusService::start(IbusConfig::default());
    assert!(!off.set_car_clock());
    let (mut board, ibus) = start_on_board(IbusConfig::default(), "clock");
    nothing_sent_to_board(&mut board);
    // Asked, one line with the time as it is when it goes.
    assert!(ibus.set_car_clock());
    let sent = sent_to_board(&mut board, 1);
    let time = sent[0]
        .strip_prefix("TIME ")
        .unwrap_or_else(|| panic!("{sent:?}"));
    let shape = time
        .chars()
        .map(|c| if c.is_ascii_digit() { '9' } else { c })
        .collect::<String>();
    assert_eq!(shape, "9999-99-99 99:99:99");
    // The board's reply, then its event: logged.
    board
        .write_all(b"OK TIME at=2026-11-26T19:46 wait=30\nEVT CLOCK result=busy at=2026-11-26T19:46\nEVT IGN state=on\n")
        .unwrap();
    wait_for(&ibus, |v| v.ignition == Some(Ignition::On));
    assert_eq!(ibus.snapshot().bad_lines, 0);
    // Once is once.
    nothing_sent_to_board(&mut board);
    // Unplugged, the board is not asked.
    drop(board);
    wait_for(&ibus, |v| !v.interface);
    assert!(!ibus.set_car_clock());
}

#[test]
fn the_board_is_told_whether_to_ask_the_pdc() {
    let (mut board, ibus) = start_on_board(IbusConfig::default(), "pdc");
    // Another view: the board, which starts each session without asking the
    // PDC, is told nothing.
    nothing_sent_to_board(&mut board);
    ibus.set_pdc(true);
    assert_eq!(sent_to_board(&mut board, 1), ["PDC ON"]);
    // In reverse, the board asks the PDC, and its distances show.
    board
        .write_all(
            b"OK PDC state=on\n\
              EVT SENSORS handbrake=off reverse=on\n\
              EVT PDC state=asking fl=255 flc=255 frc=255 fr=255 rl=62 rlc=48 rrc=51 rr=90\n",
        )
        .unwrap();
    wait_for(&ibus, |v| v.pdc == Some(EXAMPLE_PDC));
    assert_eq!(ibus.snapshot().reverse, Some(true));
    // The same choice again: nothing more.
    ibus.set_pdc(true);
    nothing_sent_to_board(&mut board);
    // Another view again: told once.
    ibus.set_pdc(false);
    assert_eq!(sent_to_board(&mut board, 1), ["PDC OFF"]);
    nothing_sent_to_board(&mut board);
}

#[test]
fn the_shutdown_is_due_once_the_ignition_has_stayed_off() {
    let (mut board, ibus) = start_on_board(
        IbusConfig {
            shutdown_delay_s: 0,
            ..IbusConfig::default()
        },
        "",
    );
    assert!(!ibus.shutdown_due());
    // Ignition off, then back on for an engine restart.
    board.write_all(b"EVT IGN state=off\n").unwrap();
    wait_for(&ibus, |v| v.ignition == Some(Ignition::Off));
    assert!(ibus.shutdown_due());
    board.write_all(b"EVT IGN state=on\n").unwrap();
    wait_for(&ibus, |v| v.ignition == Some(Ignition::On));
    assert!(!ibus.shutdown_due());
    // With shutdown off in core.toml, never.
    let (mut board, kept_on) = start_on_board(
        IbusConfig {
            shutdown: false,
            shutdown_delay_s: 0,
            ..IbusConfig::default()
        },
        "",
    );
    board.write_all(b"EVT IGN state=off\n").unwrap();
    wait_for(&kept_on, |v| v.ignition == Some(Ignition::Off));
    assert!(!kept_on.shutdown_due());
}

#[test]
fn the_interface_is_read_line_by_line_and_its_loss_noticed() {
    let (mut board, ibus) = start_on_board(IbusConfig::default(), "monitor");
    // Debug lines, a line too long to be the board's, and events, one of
    // them split across writes.
    board
        .write_all(b"DBG IBUS1 RX 1 8004BF110329\r\nEVT IGN state=on\r\nEVT SPEED kmh=1")
        .unwrap();
    board
        .write_all(b"20 rpm=3000\r\nEVT TEMP outside=-10 coolant=90\r\n")
        .unwrap();
    wait_for(&ibus, |v| v.coolant_c.is_some());
    board.write_all(&[b'x'; MAX_LINE + 1]).unwrap();
    board.write_all(b"\nEVT IGN state=on\n").unwrap();
    wait_for(&ibus, |v| v.events == 4);
    let v = ibus.snapshot();
    assert_eq!((v.status.as_str(), v.bad_lines), ("Connected", 1));
    assert_eq!(v.ignition, Some(Ignition::On));
    assert_eq!((v.speed_kmh, v.rpm), (Some(120), Some(3000)));
    assert_eq!((v.outside_c, v.coolant_c), (Some(-10), Some(90)));
    // New readings call for a snapshot at once; the same ones again do not.
    assert!(ibus.take().changed);
    board.write_all(b"EVT SPEED kmh=120 rpm=3000\n").unwrap();
    wait_for(&ibus, |v| v.events == 5);
    assert_eq!(ibus.take(), Heard::default());
    // Unplugged: what the board said no longer holds.
    drop(board);
    wait_for(&ibus, |v| {
        v.status == "Interface lost" && v.ignition.is_none()
    });
    assert_eq!(ibus.snapshot().events, 5);
}

#[test]
fn a_missing_or_disabled_interface_says_so() {
    let missing = IbusService::start(IbusConfig {
        enabled: true,
        device: "/dev/serial/by-id/no-such-board".into(),
        ..IbusConfig::default()
    });
    wait_for(&missing, |v| v.status == "Interface not connected");
    let off = IbusService::start(IbusConfig {
        enabled: false,
        ..IbusConfig::default()
    });
    assert_eq!(off.snapshot().status, "Off in core.toml");
}

/// Talks with the real board for a few seconds and prints what it said.
#[test]
#[ignore = "requires the carrier board"]
fn live_ibus_interface() {
    let ibus = IbusService::start(IbusConfig::default());
    thread::sleep(Duration::from_secs(6));
    let vehicle = ibus.snapshot();
    println!("{vehicle:#?}");
    assert!(vehicle.interface, "no session: {}", vehicle.status);
}
