use std::net::{SocketAddr, TcpListener};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::listen::WirelessListener;

#[test]
fn phones_on_the_hotspot_are_accepted_as_soon_as_they_connect() {
    let (wake, _woken) = mpsc::sync_channel(1);
    // TEST-NET-1 is never assigned, like the hotspot's address while it is
    // off or starting: the listener is ready anyway.
    let mut off = WirelessListener::new(SocketAddr::from(([192, 0, 2, 1], 0)));
    assert!(off.accept(&wake).is_none());
    assert!(off.listener.is_some());
    let free = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let mut on = WirelessListener::new(free);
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
    let transport = on.accept(&wake).expect("the phone was not accepted");
    assert_eq!(transport.peer, phone.local_addr().unwrap());
}

#[test]
fn the_view_is_lent_to_one_phone_at_a_time() {
    use std::sync::{Arc, RwLock};

    use super::{LentInput, ProjectionScreen, State};
    use crate::services::events;
    use crate::services::frames::FrameSize;
    use navbridge_common::{
        NavigationKey, ProjectionEvent, ProjectionPhase, ProjectionSnapshot, TouchKind,
    };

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
        hardware: false,
        input: Arc::default(),
        carplay_end: Arc::default(),
    };
    // Not lent: the input is Android Auto's.
    assert!(!screen.give(LentInput::Key(NavigationKey::Select, true)));
    let mut lent = screen.lend("iPhone", "CarPlay").unwrap();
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
