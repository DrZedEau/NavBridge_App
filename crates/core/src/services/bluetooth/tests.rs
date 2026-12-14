use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::agent::Agent;
use super::bluez::{
    adapter, already_open, bluetooth_address, device_path, is_phone, offer_headset, paired_phones,
    register_services, unregister_services, Device, AGENT, HANDS_FREE_GATEWAY_UUID,
    HEADSET_GATEWAY_UUID, HEADSET_PROFILE, WIRELESS_PROFILE,
};
use super::profiles::{HeadsetProfile, WirelessProfile, JOINING_TIME};
use super::rfcomm::listened;
use super::worker::{call_in_turn, newly_paired, to_call};
use super::*;
use crate::services::wifi;
use zbus::blocking::Connection;
use zbus::zvariant::OwnedObjectPath;

#[test]
fn adapter_addresses_reach_sockets_least_significant_byte_first() {
    assert_eq!(
        bluetooth_address("2C:CF:67:E1:98:4D"),
        Some([0x4d, 0x98, 0xe1, 0x67, 0xcf, 0x2c])
    );
    assert_eq!(bluetooth_address("2C:CF:67:E1:98"), None);
    assert_eq!(bluetooth_address("2C:CF:67:E1:98:4D:00"), None);
    assert_eq!(bluetooth_address("2C:CF:67:E1:98:XX"), None);
}

#[test]
fn wireless_off_cancels_android_setup_and_rejects_late_results() {
    use std::io::Read;

    let mut shared = Shared::default();
    let (link, mut phone) = UnixStream::pair().unwrap();
    assert!(shared.open_setup(link.try_clone().unwrap()).is_none());
    shared.aa_setups = Some(HashMap::new());
    let old = shared.open_setup(link.try_clone().unwrap()).unwrap();
    assert!(shared.setup_active(old));
    shared.joining = Some(("Pixel".into(), Instant::now() + JOINING_TIME));
    shared.close_setups();
    phone
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    assert_eq!(phone.read(&mut [0]).unwrap(), 0);
    assert!(!shared.is_joining());

    shared.aa_setups = Some(HashMap::new());
    let (next, _phone) = UnixStream::pair().unwrap();
    let current = shared.open_setup(next).unwrap();
    assert!(!shared.setup_active(old));
    assert!(!shared.finish_setup(old));
    assert!(shared.finish_setup(current));
}

#[test]
fn hands_free_opens_on_the_phones_bluez_object_unless_already_open() {
    assert_eq!(
        device_path("64:9d:38:e1:b6:24"),
        "/org/bluez/hci0/dev_64_9D_38_E1_B6_24"
    );
    assert!(already_open("org.bluez.Error.AlreadyConnected"));
    assert!(already_open("org.bluez.Error.InProgress"));
    // A phone out of range, or one refusing calls, is a failure to log.
    assert!(!already_open("org.bluez.Error.Failed"));
    assert!(!already_open("org.bluez.Error.NotAvailable"));
}

#[test]
fn only_paired_phones_are_called() {
    let gateway = vec![HEADSET_GATEWAY_UUID.to_uppercase()];
    let hands_free = vec![HANDS_FREE_GATEWAY_UUID.into()];
    let keyboard = vec!["00001124-0000-1000-8000-00805f9b34fb".to_string()];
    assert!(is_phone(true, &gateway));
    assert!(is_phone(true, &hands_free));
    assert!(!is_phone(false, &gateway));
    assert!(!is_phone(true, &keyboard));
}

#[test]
fn calls_stop_once_a_phone_sets_up() {
    let phones: Vec<(String, String)> = ["Pixel 10", "Pixel 8"]
        .map(|name| (name.to_string(), name.to_string()))
        .to_vec();
    let setup_time = Duration::from_millis(500);
    let joining = |name: &str| Some((name.to_string(), Instant::now() + JOINING_TIME));

    // The first phone answers, and its Android Auto connects a moment
    // later: the second is not called.
    let shared = Arc::new(Mutex::new(Shared::default()));
    let answered = AtomicBool::new(false);
    let mut called = Vec::new();
    call_in_turn(&phones, &shared, &answered, setup_time, |phone: &String| {
        called.push(phone.clone());
        let (shared, phone) = (shared.clone(), phone.clone());
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            shared.lock().unwrap().joining = Some((phone, Instant::now() + JOINING_TIME));
        });
        Ok(())
    });
    assert_eq!(called, ["Pixel 10"]);
    assert!(answered.load(Ordering::Relaxed));

    // A phone that answers without setting up holds up the next call by
    // `setup_time`...
    let (shared, answered) = (Mutex::new(Shared::default()), AtomicBool::new(false));
    let (mut called, started) = (Vec::new(), Instant::now());
    call_in_turn(&phones, &shared, &answered, setup_time, |phone: &String| {
        called.push(phone.clone());
        Ok(())
    });
    assert_eq!(called, ["Pixel 10", "Pixel 8"]);
    assert!(started.elapsed() >= setup_time);

    // ...and one that is away does not.
    let (mut called, started) = (Vec::new(), Instant::now());
    call_in_turn(&phones, &shared, &answered, setup_time, |phone: &String| {
        called.push(phone.clone());
        match phone.as_str() {
            "Pixel 10" => Err(zbus::Error::Failure("br-connection-page-timeout".into())),
            _ => Ok(()),
        }
    });
    assert_eq!(called, ["Pixel 10", "Pixel 8"]);
    assert!(started.elapsed() < setup_time);

    // A phone whose hands-free connection is already open answered: the
    // next waits for its setup too.
    let (shared, answered) = (Mutex::new(Shared::default()), AtomicBool::new(false));
    let (mut called, started) = (Vec::new(), Instant::now());
    call_in_turn(&phones, &shared, &answered, setup_time, |phone: &String| {
        called.push(phone.clone());
        match phone.as_str() {
            "Pixel 10" => Err(zbus::Error::MethodError(
                "org.bluez.Error.AlreadyConnected".try_into().unwrap(),
                None,
                zbus::message::Message::method_call("/", "Ping")
                    .unwrap()
                    .build(&())
                    .unwrap(),
            )),
            _ => Ok(()),
        }
    });
    assert_eq!(called, ["Pixel 10", "Pixel 8"]);
    assert!(answered.load(Ordering::Relaxed));
    assert!(started.elapsed() >= setup_time);

    // While a phone sets up, nobody is called.
    let shared = Mutex::new(Shared {
        joining: joining("Pixel 8"),
        ..Shared::default()
    });
    call_in_turn(&phones, &shared, &answered, setup_time, |_: &String| {
        panic!("a phone was called during another's setup")
    });

    // Nor while an iPhone's iAP2 link is open; closing the links, as
    // wireless mode's end does, ends it for the iPhone too.
    let shared = Mutex::new(Shared::default());
    let (link, iphone) = std::os::unix::net::UnixStream::pair().unwrap();
    shared.lock().unwrap().open_iap2(device("dev_A"), link);
    call_in_turn(&phones, &shared, &answered, setup_time, |_: &String| {
        panic!("a phone was called while an iPhone's iAP2 link was open")
    });
    assert_eq!(shared.lock().unwrap().close_iap2(), 1);
    assert!(!shared.lock().unwrap().is_joining());
    let mut byte = [0u8; 1];
    assert_eq!(std::io::Read::read(&mut &iphone, &mut byte).unwrap(), 0);
}

fn device(name: &str) -> OwnedObjectPath {
    OwnedObjectPath::try_from(format!("/org/bluez/hci0/{name}")).unwrap()
}

#[test]
fn disconnecting_an_iphone_closes_only_its_iap2_links() {
    let mut shared = Shared::default();
    let (first, first_iphone) = std::os::unix::net::UnixStream::pair().unwrap();
    let (other, _other_iphone) = std::os::unix::net::UnixStream::pair().unwrap();
    shared.open_iap2(device("dev_A"), first);
    shared.open_iap2(device("dev_B"), other);
    assert_eq!(shared.close_iap2_of(&device("dev_A")), 1);
    assert_eq!(shared.close_iap2_of(&device("dev_A")), 0);
    let mut byte = [0u8; 1];
    assert_eq!(
        std::io::Read::read(&mut &first_iphone, &mut byte).unwrap(),
        0
    );
    assert!(shared.is_joining(), "the other iPhone's link is still open");
}

#[test]
fn only_the_default_phone_is_called_while_it_is_paired() {
    let phones = [
        phone("Pixel 10", "64:9D:38:E1:B6:24"),
        phone("Pixel 8", "A0:B1:C2:D3:E4:F5"),
    ];
    let names = |default| -> Vec<String> {
        to_call(&phones, default)
            .into_iter()
            .map(|phone| phone.name)
            .collect()
    };
    assert_eq!(names(None), ["Pixel 10", "Pixel 8"]);
    // Its address, whichever its case.
    assert_eq!(names(Some("a0:b1:c2:d3:e4:f5")), ["Pixel 8"]);
    // A default phone no longer paired: every phone, as without one.
    assert_eq!(names(Some("00:11:22:33:44:55")), ["Pixel 10", "Pixel 8"]);
}

fn phone(name: &str, address: &str) -> Phone {
    Phone {
        path: OwnedObjectPath::try_from(format!(
            "/org/bluez/hci0/dev_{}",
            address.replace(':', "_")
        ))
        .unwrap(),
        address: address.into(),
        name: name.into(),
        iphone: false,
    }
}

/// The service as the menu uses it, without a Bluetooth thread.
fn service(phones: Vec<Phone>) -> BluetoothService {
    BluetoothService {
        requests: None,
        shared: Arc::new(Mutex::new(Shared {
            phones,
            ..Shared::default()
        })),
        last: Cell::new(None),
        worker: None,
    }
}

#[test]
fn pairing_counts_down_from_120_s_until_stopped() {
    let bluetooth = service(Vec::new());
    assert_eq!(bluetooth.pairing_left(), None);
    bluetooth.start_pairing();
    assert_eq!(bluetooth.pairing_left(), Some(120));
    assert!(bluetooth.shared.lock().unwrap().pairing());
    bluetooth.stop_pairing();
    assert_eq!(bluetooth.pairing_left(), None);
    // Its time up, it is shown closed before the Bluetooth thread closes it.
    bluetooth.shared.lock().unwrap().pairing_until = Some(Instant::now());
    assert_eq!(bluetooth.pairing_left(), None);
}

#[test]
fn pairing_closes_on_a_new_phone_however_it_paired() {
    let device = |name: &str, address: &str, paired: bool| {
        let phone = phone(name, address);
        Device {
            path: phone.path,
            name: phone.name,
            paired,
            connected: true,
        }
    };
    let pixel = device("Pixel 10", "64:9D:38:E1:B6:24", true);
    let before = vec![pixel.path.clone()];
    // The phones paired already, and one still pairing: none is new.
    let pairing = [pixel, device("Galaxy S25", "A0:B1:C2:D3:E4:F5", false)];
    assert!(newly_paired(&before, &pairing).is_none());
    // Paired now.
    let [pixel, mut galaxy] = pairing;
    galaxy.paired = true;
    let paired = [pixel, galaxy];
    assert_eq!(newly_paired(&before, &paired).unwrap().name, "Galaxy S25");
}

#[test]
fn a_disconnected_phone_is_turned_away_and_ends_its_session() {
    let pixel = phone("Pixel 10", "64:9D:38:E1:B6:24");
    let bluetooth = service(vec![pixel.clone(), phone("Pixel 8", "A0:B1:C2:D3:E4:F5")]);
    let phones = bluetooth.phones();
    assert_eq!(phones[0].name, "Pixel 10");
    assert_eq!(phones[1].name, "Pixel 8");
    bluetooth.shared.lock().unwrap().last_setup = Some(pixel.path.clone());

    // Not the session's phone.
    assert_eq!(bluetooth.disconnect(&phones[1].id), Some(false));
    // The session's.
    assert_eq!(bluetooth.disconnect(&phones[0].id), Some(true));
    assert_eq!(bluetooth.disconnect(&phones[0].id), Some(true));
    // No such phone.
    assert_eq!(bluetooth.disconnect(&PhoneId("unknown".into())), None);
    let shared = bluetooth.shared.lock().unwrap();
    assert_eq!(shared.turned_away.len(), 2);
    assert!(shared.turned_away.contains(&pixel.path));
}

#[test]
fn a_forgotten_phone_ends_its_session() {
    let pixel = phone("Pixel 10", "64:9D:38:E1:B6:24");
    let bluetooth = service(vec![pixel.clone(), phone("Pixel 8", "A0:B1:C2:D3:E4:F5")]);
    bluetooth.shared.lock().unwrap().last_setup = Some(pixel.path.clone());

    // Not the session's phone.
    let phones = bluetooth.phones();
    assert_eq!(bluetooth.forget(&phones[1].id), Some(false));
    // The session's.
    assert_eq!(bluetooth.forget(&phones[0].id), Some(true));
    // No such phone.
    assert_eq!(bluetooth.forget(&PhoneId("unknown".into())), None);
    // Unpairing is BlueZ's: the phones are listed again once it has, and
    // none is turned away for it.
    assert_eq!(bluetooth.phones(), phones);
    assert!(bluetooth.shared.lock().unwrap().turned_away.is_empty());
}

#[test]
fn a_refresh_before_the_command_cannot_redirect_a_phone_action() {
    let a = phone("iPhone", "11:22:33:44:55:66");
    let b = phone("iPhone", "66:55:44:33:22:11");
    let mut bluetooth = service(vec![a.clone(), b.clone()]);
    let (tx, rx) = mpsc::channel();
    bluetooth.requests = Some(tx);
    let selected = bluetooth.phones().remove(0).id;
    {
        let mut shared = bluetooth.shared.lock().unwrap();
        shared.phones.reverse();
        shared.last_setup = Some(b.path.clone());
    }
    assert_eq!(bluetooth.disconnect(&selected), Some(false));
    assert!(matches!(rx.try_recv(), Ok(Request::Disconnect(path)) if path == a.path));
    assert_eq!(bluetooth.forget(&selected), Some(false));
    assert!(matches!(rx.try_recv(), Ok(Request::Forget(path)) if path == a.path));
    bluetooth.shared.lock().unwrap().phones = vec![b];
    assert_eq!(bluetooth.disconnect(&selected), None);
    assert_eq!(bluetooth.forget(&selected), None);
    assert!(rx.try_recv().is_err());
    assert_eq!(bluetooth.shared.lock().unwrap().turned_away, [a.path]);
}

/// Registers NavBridge's services with the real BlueZ, then removes them.
/// The adapter's name and visibility are left alone.
#[test]
#[ignore = "requires BlueZ"]
fn live_bluez_registration() {
    let shared = Arc::new(Mutex::new(Shared::default()));
    let connection = Connection::system().unwrap();
    {
        let server = connection.object_server();
        server.at(AGENT, Agent(shared.clone())).unwrap();
        server
            .at(
                WIRELESS_PROFILE,
                WirelessProfile(shared, wifi::HotspotWatch::default()),
            )
            .unwrap();
        server.at(HEADSET_PROFILE, HeadsetProfile).unwrap();
    }
    let adapter = adapter(&connection).unwrap();
    println!(
        "adapter: powered {}, pairable {}, discoverable {}",
        adapter.powered().unwrap(),
        adapter.pairable().unwrap(),
        adapter.discoverable().unwrap()
    );
    register_services(&connection, true, true).unwrap();
    // Twice is fine, as after a restart of NavBridge, and the headset service
    // comes and goes with bluez-alsa.
    let channel = register_services(&connection, true, false).unwrap();
    offer_headset(&connection, true).unwrap();
    offer_headset(&connection, true).unwrap();
    offer_headset(&connection, false).unwrap();
    offer_headset(&connection, false).unwrap();
    let device = bluetooth_address(&adapter.address().unwrap()).unwrap();
    assert!(
        listened(device, channel),
        "BlueZ is not on channel {channel}"
    );
    println!("Android Auto wireless service on RFCOMM channel {channel}");
    println!(
        "paired phones: {}",
        paired_phones(&connection).unwrap().len()
    );
    unregister_services(&connection).unwrap();
    assert!(!listened(device, channel), "channel {channel} still taken");
}

#[test]
fn only_a_bluetooth_socket_has_an_adapter_address() {
    let (socket, _) = std::os::unix::net::UnixStream::pair().unwrap();
    assert_eq!(super::rfcomm::local_address(&socket), None);
}
