use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::listen::WirelessListener;
use super::transport::Transport;

#[test]
fn phones_on_the_hotspot_are_accepted_as_soon_as_they_connect() {
    let (wake, _woken) = mpsc::sync_channel(1);
    // TEST-NET-1 is never assigned, like the hotspot's address while it is
    // starting: while wireless is enabled the listener is ready anyway.
    let starting = WirelessListener::new(SocketAddr::from(([192, 0, 2, 1], 0)), true);
    assert!(starting.accept(&wake).is_none());
    assert!(starting.listening_address().is_some());
    let free = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let on = WirelessListener::new(free, true);
    assert!(on.accept(&wake).is_none(), "nobody has connected yet");
    // Without a phone, the wait lasts the whole pause...
    let started = Instant::now();
    on.wait(Duration::from_millis(100));
    assert!(started.elapsed() >= Duration::from_millis(100));
    // ...and a phone connecting ends it at once.
    let phone = std::net::TcpStream::connect(free).unwrap();
    let started = Instant::now();
    on.wait(Duration::from_secs(5));
    assert!(started.elapsed() < Duration::from_secs(1));
    let Some(Transport::Wifi(transport, _)) = on.accept(&wake) else {
        panic!("the phone was not accepted");
    };
    assert_eq!(transport.peer, phone.local_addr().unwrap());
}

#[test]
fn wireless_off_releases_the_port_and_retires_only_the_old_wifi_session() {
    use std::io::Read;

    let (wake, _woken) = mpsc::sync_channel(1);
    let address = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let hotspot = WirelessListener::new(address, false);
    assert!(hotspot.accept(&wake).is_none());
    assert!(TcpStream::connect(address).is_err());
    // The developer connection uses TCP too, independently of the hotspot.
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let dev = Transport::Tcp(
        super::tcp::Transport::connect(server.local_addr().unwrap(), &wake).unwrap(),
    );
    let (mut peer, _) = server.accept().unwrap();
    hotspot.set_enabled(true);
    let phone = TcpStream::connect(address).unwrap();
    let first = hotspot.accept(&wake).unwrap();
    hotspot.set_enabled(true);
    assert!(!first.wireless_ended());
    // A second phone is queued when the user turns wireless mode off.
    let _queued = TcpStream::connect(address).unwrap();
    hotspot.set_enabled(false);
    assert!(hotspot.accept(&wake).is_none());
    assert!(TcpStream::connect(address).is_err());
    hotspot.set_enabled(true);
    assert!(first.wireless_ended());
    assert!(hotspot.accept(&wake).is_none(), "old backlog survived");
    let _next = TcpStream::connect(address).unwrap();
    let second = hotspot.accept(&wake).unwrap();
    assert!(!second.wireless_ended());
    hotspot.set_enabled(false);
    assert!(second.wireless_ended());
    drop(first);
    assert_eq!((&phone).read(&mut [0]).unwrap(), 0);
    assert!(!dev.wireless_ended());
    dev.write(b"ok").unwrap();
    let mut received = [0; 2];
    peer.read_exact(&mut received).unwrap();
    assert_eq!(&received, b"ok");
}

fn test_screen() -> (super::ProjectionScreen, super::EventReceiver) {
    use std::sync::{Arc, RwLock};

    use super::{ProjectionScreen, State};
    use crate::services::events;
    use crate::services::frames::FrameSize;
    use navbridge_common::ProjectionSnapshot;

    let state = Arc::new(RwLock::new(State {
        projection: ProjectionSnapshot {
            decoder: "Android Auto's decoder".into(),
            ..Default::default()
        },
        night: false,
        parked: false,
        gnss: false,
        speedometer: false,
        speed: None,
        low_beam: None,
        held: false,
        failure: None,
        turns: Default::default(),
    }));
    let (sender, received) = events::channel().unwrap();
    let screen = ProjectionScreen {
        state: state.clone(),
        events: sender,
        frame_path: std::env::temp_dir()
            .join(format!("navbridge-lent-test-{}.rgba", std::process::id())),
        frame_size: FrameSize::default(),
        codecs: Arc::default(),
        input: Arc::default(),
        carplay_end: Arc::default(),
    };
    (screen, received)
}

#[test]
fn only_a_new_codec_preference_restarts_active_carplay() {
    use navbridge_common::{CodecChoice, VideoCodec};
    let (screen, _events) = test_screen();
    let (end, ended) = std::sync::mpsc::channel();
    screen.on_carplay_end_request(move |reason| end.send(reason).unwrap());
    assert!(screen.change_codec(CodecChoice::H264));
    assert!(ended.try_recv().is_err());
    let turn = screen.carplay_turn("iPhone");
    assert_eq!(screen.video_preferences().1, VideoCodec::H264);
    // Auto resolves to H.264 here, but the menu preference changed.
    assert!(screen.change_codec(CodecChoice::Auto));
    assert_eq!(
        ended.try_recv().unwrap(),
        super::CarPlayEndReason::DisplayChanged
    );
    drop(turn);
    let _next = screen.carplay_turn("iPhone");
    assert_eq!(screen.video_preferences().1, VideoCodec::H264);
    assert!(!screen.change_codec(CodecChoice::Auto));
    assert!(ended.try_recv().is_err());
    assert!(screen.change_codec(CodecChoice::H265));
    assert_eq!(
        ended.try_recv().unwrap(),
        super::CarPlayEndReason::DisplayChanged
    );
    assert_eq!(screen.video_preferences().1, VideoCodec::H265);
    assert!(!screen.change_codec(CodecChoice::H265));
    assert!(ended.try_recv().is_err());
}

#[test]
fn carplay_restarts_for_new_margins_but_not_for_a_larger_window() {
    let (screen, _events) = test_screen();
    let (end, ended) = std::sync::mpsc::channel();
    screen.on_carplay_end_request(move |reason| end.send(reason).unwrap());
    assert!(screen.change_frame_size(320, 240));
    assert!(ended.try_recv().is_err(), "idle");
    let _turn = screen.carplay_turn("iPhone");
    assert!(screen.change_frame_size(640, 480));
    assert!(!screen.change_frame_size(640, 480));
    assert!(ended.try_recv().is_err(), "still 4:3");
    for (width, margin) in [(400, 0), (320, 160)] {
        assert!(screen.change_frame_size(width, 240));
        assert_eq!(screen.margin_width(), margin);
        assert_eq!(
            ended.try_recv().unwrap(),
            super::CarPlayEndReason::DisplayChanged
        );
        assert!(ended.try_recv().is_err());
    }
}

#[test]
fn only_a_new_ui_size_restarts_active_carplay_and_keeps_the_codec() {
    use navbridge_common::{CodecChoice, UiSize, VideoCodec};
    let (screen, _events) = test_screen();
    let (end, ended) = std::sync::mpsc::channel();
    screen.on_carplay_end_request(move |reason| end.send(reason).unwrap());
    assert!(screen.change_codec(CodecChoice::H265));
    assert!(screen.change_dpi(UiSize::Normal.dpi()));
    assert!(ended.try_recv().is_err());
    let mut turn = screen.carplay_turn("iPhone");
    for (old, new) in [
        (UiSize::Normal, UiSize::Small),
        (UiSize::Small, UiSize::Normal),
    ] {
        let (old, new) = (old.dpi(), new.dpi());
        assert_eq!(screen.video_preferences(), (old, VideoCodec::H265));
        assert!(!screen.change_dpi(old));
        assert!(ended.try_recv().is_err());
        assert!(screen.change_dpi(new));
        assert_eq!(
            ended.try_recv().unwrap(),
            super::CarPlayEndReason::DisplayChanged
        );
        drop(turn);
        turn = screen.carplay_turn("iPhone");
        assert_eq!(screen.video_preferences(), (new, VideoCodec::H265));
        assert!(ended.try_recv().is_err());
    }
}

#[test]
fn the_view_is_lent_to_one_phone_at_a_time() {
    use super::LentInput;
    use navbridge_common::{NavigationKey, ProjectionEvent, ProjectionPhase, TouchKind};
    let (screen, received) = test_screen();
    let state = screen.state.clone();
    // Not lent: the input is Android Auto's.
    assert!(!screen.carplay_has_view());
    assert!(!screen.give(LentInput::Key(NavigationKey::Select, true)));
    let mut lent = screen.lend("iPhone", "CarPlay").unwrap();
    assert!(screen.carplay_has_view());
    // Lent: the phone that has the view gets it.
    let input = lent.take_input().unwrap();
    assert!(screen.give(LentInput::Key(NavigationKey::Select, true)));
    assert!(screen.give(LentInput::Touch(TouchKind::Down, 10, 20)));
    // The car's state first: day, and restricted, as not parked.
    assert_eq!(
        input.try_iter().collect::<Vec<_>>(),
        [
            LentInput::Night(false),
            LentInput::Restricted(true),
            LentInput::Key(NavigationKey::Select, true),
            LentInput::Touch(TouchKind::Down, 10, 20)
        ]
    );
    {
        let s = &state.read().unwrap().projection;
        assert!(s.phone_connected && s.wireless && !s.streaming);
        assert_eq!(
            (s.phone_name.as_str(), s.phase.clone()),
            ("iPhone", ProjectionPhase::Starting)
        );
        assert!(s.decoder.ends_with(" h264 (software)"), "{}", s.decoder);
    }
    // One phone at a time.
    assert!(screen.lend("Another phone", "CarPlay").is_err());
    // The first access unit shows the view.
    lent.push(&[0, 0, 0, 1, 0x65, 0x88, 0x84]);
    {
        let s = &state.read().unwrap().projection;
        assert!(s.streaming);
        assert_eq!(s.phase, ProjectionPhase::Running);
        assert_eq!(s.status, "CarPlay streaming over Wi-Fi");
    }
    // The phone gone, the view is back as it was, and so is the input.
    drop(lent);
    assert!(!screen.carplay_has_view());
    assert!(!screen.give(LentInput::Key(NavigationKey::Back, true)));
    assert!(
        input.recv().is_err(),
        "the phone's input ends with the view"
    );
    {
        let s = &state.read().unwrap().projection;
        assert!(!s.phone_connected && !s.streaming && !s.wireless && s.phone_name.is_empty());
        assert_eq!(s.phase, ProjectionPhase::WaitingForPhone);
        assert_eq!(s.decoder, "Android Auto's decoder");
    }
    assert_eq!(
        received.take(),
        [
            ProjectionEvent::PhoneConnected,
            ProjectionEvent::StreamingReady,
            ProjectionEvent::PhoneDisconnected
        ]
    );
    // Lent again at night, parked and standing still: unrestricted; the
    // I-Bus's speed above 0 restricts it whatever the handbrake says.
    {
        let mut s = state.write().unwrap();
        (s.night, s.parked, s.speed) = (true, true, Some(0));
    }
    let mut lent = screen.lend("iPhone", "CarPlay").unwrap();
    let input = lent.take_input().unwrap();
    assert_eq!(
        input.try_iter().collect::<Vec<_>>(),
        [LentInput::Night(true), LentInput::Restricted(false)]
    );
    state.write().unwrap().speed = Some(3);
    assert!(state.read().unwrap().restricted());
}
