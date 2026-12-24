use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::iap2::accessory::{Controller, Hotspot, Note, Restart, StartSession, WifiConfiguration};
use super::iap2::authentication::{answer, Step};
use super::iap2::control::*;
use super::iap2::delivery::{Event, Link, DETECT_INTERVAL, DETECT_TRIES, SYN_INTERVAL, SYN_TRIES};
use super::iap2::identification::*;
use super::iap2::link::*;
use super::iap2::{CONTROL_SESSION, EXTERNAL_ACCESSORY_SESSION, FILE_TRANSFER_SESSION};
use super::keys::LongTermKey;
use super::location::Offer;
use super::mfi::*;
use super::receiver::{read_request, Announcement};
use super::usb::*;

/// A coprocessor that keeps its registers in memory: busy for the first read
/// of the status register after a signing starts, as the real one is.
#[derive(Default)]
struct FakeChip {
    registers: HashMap<u8, Vec<u8>>,
    writes: Vec<(u8, Vec<u8>)>,
    busy: bool,
}

impl FakeChip {
    fn new(certificate: &[u8]) -> Self {
        let mut chip = Self::default();
        chip.registers.insert(REG_PROTOCOL_MAJOR, vec![3]);
        chip.registers.insert(
            REG_CERTIFICATE_LENGTH,
            (certificate.len() as u16).to_be_bytes().to_vec(),
        );
        chip.registers
            .insert(REG_CERTIFICATE_DATA, certificate.to_vec());
        chip
    }
}

impl Registers for FakeChip {
    fn read(&mut self, register: u8, length: usize) -> io::Result<Vec<u8>> {
        if register == REG_AUTH_CONTROL_STATUS && std::mem::take(&mut self.busy) {
            return Err(io::Error::other("NAK"));
        }
        let mut value = self.registers.get(&register).cloned().unwrap_or_default();
        value.resize(length, 0);
        Ok(value)
    }

    fn write(&mut self, register: u8, data: &[u8]) -> io::Result<()> {
        self.writes.push((register, data.to_vec()));
        if register == REG_AUTH_CONTROL_STATUS && data == [AUTH_START] {
            // The "signature": the challenge reversed.
            let challenge = &self.writes[self.writes.len() - 2].1;
            let signature: Vec<u8> = challenge.iter().rev().copied().collect();
            self.registers.insert(
                REG_SIGNATURE_LENGTH,
                (signature.len() as u16).to_be_bytes().to_vec(),
            );
            self.registers.insert(REG_SIGNATURE_DATA, signature);
            self.registers
                .insert(REG_AUTH_CONTROL_STATUS, vec![AUTH_DONE]);
            self.busy = true;
        }
        Ok(())
    }
}

#[test]
fn the_coprocessor_gives_its_certificate_and_signs_challenges() {
    let certificate: Vec<u8> = (0..=255).cycle().take(608).collect();
    let mut chip = Coprocessor::new(FakeChip::new(&certificate)).unwrap();
    assert_eq!(chip.protocol_major, 3);
    assert_eq!(chip.certificate().unwrap(), certificate);

    let challenge: Vec<u8> = (1..=32).collect();
    let signature = chip.sign(&challenge).unwrap();
    assert_eq!(
        signature,
        challenge.iter().rev().copied().collect::<Vec<_>>()
    );
}

#[test]
fn challenges_the_coprocessor_cannot_sign_are_refused_before_it_is_asked() {
    let mut chip = Coprocessor::new(FakeChip::new(b"certificate")).unwrap();
    for size in [0, 129] {
        let error = chip.sign(&vec![7; size]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
}

#[test]
fn a_bus_without_i2c_finds_no_coprocessor() {
    let error = I2cRegisters::probe(Path::new("/dev/null"), &ADDRESSES)
        .err()
        .unwrap();
    assert_eq!(error.raw_os_error(), Some(libc::ENOTTY), "{error}");
}

#[test]
fn the_coprocessor_is_looked_for_where_core_toml_says() {
    use super::CarPlayConfig;
    // The NavBridge CM4 board's, with a CM4 or a CM5: both addresses in turn.
    let config = CarPlayConfig::default();
    assert_eq!(config.mfi_bus, Path::new("/dev/i2c-10"));
    assert_eq!(config.mfi_addresses(), [0x10, 0x11]);
    assert_eq!(config.check(), Ok(()));
    // A board whose coprocessor has another address: that one alone.
    let config = CarPlayConfig {
        mfi_address: Some(0x12),
        ..CarPlayConfig::default()
    };
    assert_eq!(config.mfi_addresses(), [0x12]);
    assert_eq!(config.check(), Ok(()));
    for address in [0x00, 0x07, 0x78, 0x80, 0x110] {
        let config = CarPlayConfig {
            mfi_address: Some(address),
            ..CarPlayConfig::default()
        };
        assert!(config.check().is_err(), "0x{address:02X}");
    }
}

#[test]
#[ignore = "requires the board's MFi coprocessor"]
fn live_coprocessor_on_the_default_bus() {
    use super::CarPlayConfig;
    let config = CarPlayConfig::default();
    let (registers, address) =
        I2cRegisters::probe(&config.mfi_bus, &config.mfi_addresses()).unwrap();
    let mut chip = Coprocessor::new(registers).unwrap();
    let certificate = chip.certificate().unwrap();
    println!(
        "coprocessor at 0x{address:02X} on {}: protocol {}, certificate {} bytes",
        config.mfi_bus.display(),
        chip.protocol_major,
        certificate.len()
    );
    assert_eq!(chip.protocol_major, 3);
    // A signature, as an iPhone's challenge gets.
    let signature = chip.sign(&[0x5A; 32]).unwrap();
    println!("signed a 32-byte challenge: {} bytes", signature.len());
    assert!(!signature.is_empty());
}

#[test]
fn link_packets_sum_to_zero_and_count_their_header() {
    let ack = Packet {
        control: ACK,
        sequence: 0x2B,
        acknowledged: 0x11,
        session: 0,
        data: vec![],
    };
    let bytes = ack.encode();
    assert_eq!(bytes[..8], [0xFF, 0x5A, 0x00, 0x09, ACK, 0x2B, 0x11, 0x00]);
    assert_eq!(bytes.iter().fold(0u8, |s, &b| s.wrapping_add(b)), 0);

    let data = Packet {
        session: CONTROL_SESSION,
        data: vec![1, 2, 3],
        ..ack
    };
    let bytes = data.encode();
    assert_eq!(u16::from_be_bytes([bytes[2], bytes[3]]), 9 + 3 + 1);
    assert_eq!(bytes[9..12], [1, 2, 3]);
    assert_eq!(bytes[12], checksum(&[1, 2, 3]));
}

#[test]
fn packets_are_found_however_the_transport_splits_them() {
    let packets = [
        Packet {
            control: SYN,
            sequence: 0,
            acknowledged: 0,
            session: 0,
            data: Synchronization::accessory().encode(),
        },
        Packet {
            control: ACK,
            sequence: 1,
            acknowledged: 7,
            session: CONTROL_SESSION,
            data: vec![0x40, 0x40, 0x00, 0x06, 0xAA, 0x00],
        },
    ];
    let mut stream = vec![0x00, 0x13];
    stream.extend_from_slice(&DETECT);
    for packet in &packets {
        stream.extend(packet.encode());
    }
    let mut expected = vec![Received::Detected];
    expected.extend(packets.iter().cloned().map(Received::Packet));
    for split in 1..stream.len() {
        let mut parser = Parser::default();
        let mut received = parser.push(&stream[..split]);
        received.extend(parser.push(&stream[split..]));
        assert_eq!(received, expected, "split at {split}");
    }
}

#[test]
fn damaged_packets_are_skipped() {
    let packet = Packet {
        control: ACK,
        sequence: 3,
        acknowledged: 2,
        session: CONTROL_SESSION,
        data: vec![9; 20],
    };
    let mut damaged = packet.encode();
    damaged[12] ^= 0x01;
    let mut parser = Parser::default();
    assert_eq!(parser.push(&damaged), vec![]);
    assert_eq!(
        parser.push(&packet.encode()),
        vec![Received::Packet(packet)]
    );
}

#[test]
fn the_accessorys_synchronization_offers_its_three_sessions() {
    let offer = Synchronization::accessory();
    let bytes = offer.encode();
    assert_eq!(bytes[0], 1, "link version");
    assert_eq!(bytes.len(), 10 + 3 * 3);
    assert_eq!(
        bytes[10..],
        [
            CONTROL_SESSION,
            0,
            1,
            EXTERNAL_ACCESSORY_SESSION,
            2,
            1,
            FILE_TRANSFER_SESSION,
            1,
            2
        ]
    );
    assert_eq!(Synchronization::decode(&bytes), Some(offer));
    assert_eq!(Synchronization::decode(&bytes[..11]), None);
    let mut other_version = bytes.clone();
    other_version[0] = 2;
    assert_eq!(Synchronization::decode(&other_version), None);
}

#[test]
fn control_messages_carry_parameters_and_groups() {
    let message = Message::new(
        IDENTIFICATION_INFORMATION,
        vec![
            Parameter::string(0, "NavBridge"),
            Parameter::u16(1, 0x1234),
            Parameter::group(2, &[Parameter::u8(0, 5), Parameter::flag(1)]),
        ],
    );
    let bytes = message.encode();
    assert_eq!(
        bytes[..6],
        [0x40, 0x40, 0x00, bytes.len() as u8, 0x1D, 0x01]
    );
    assert_eq!(bytes[6..10], [0x00, 4 + 10, 0x00, 0x00]);
    assert_eq!(bytes[10..20], *b"NavBridge\0");

    let decoded = Message::decode(&bytes).unwrap();
    assert_eq!(decoded, message);
    assert_eq!(decoded.parameter(0).unwrap().text(), Some("NavBridge"));
    assert_eq!(
        decoded.parameter(2).unwrap().members().unwrap(),
        vec![Parameter::u8(0, 5), Parameter::flag(1)]
    );
}

#[test]
fn malformed_control_messages_are_refused() {
    let bytes = Message::new(START_IDENTIFICATION, vec![Parameter::u32(0, 1)]).encode();
    assert!(Message::decode(&bytes[..bytes.len() - 1]).is_err());
    let mut wrong_start = bytes.clone();
    wrong_start[0] = 0x41;
    assert!(Message::decode(&wrong_start).is_err());
    let mut short_parameter = bytes.clone();
    short_parameter[7] = 3;
    assert!(Message::decode(&short_parameter).is_err());
}

#[test]
fn authentication_is_answered_by_the_coprocessor() {
    let mut chip = Coprocessor::new(FakeChip::new(b"accessory certificate")).unwrap();
    let ask = Message::new(REQUEST_AUTHENTICATION_CERTIFICATE, vec![]);
    assert_eq!(
        answer(&mut chip, &ask).unwrap(),
        Some(Step::Reply(Message::new(
            AUTHENTICATION_CERTIFICATE,
            vec![Parameter::bytes(0, b"accessory certificate")]
        )))
    );

    let challenge = Message::new(
        REQUEST_AUTHENTICATION_CHALLENGE_RESPONSE,
        vec![Parameter::bytes(0, &[1, 2, 3])],
    );
    assert_eq!(
        answer(&mut chip, &challenge).unwrap(),
        Some(Step::Reply(Message::new(
            AUTHENTICATION_RESPONSE,
            vec![Parameter::bytes(0, &[3, 2, 1])]
        )))
    );

    let done = Message::new(AUTHENTICATION_SUCCEEDED, vec![]);
    assert_eq!(answer(&mut chip, &done).unwrap(), Some(Step::Succeeded));
    let other = Message::new(START_IDENTIFICATION, vec![]);
    assert_eq!(answer(&mut chip, &other).unwrap(), None);
}

fn fake_device(root: &Path, name: &str, attributes: &[(&str, &str)]) -> PathBuf {
    let device = root.join(name);
    fs::create_dir_all(&device).unwrap();
    for (attribute, value) in attributes {
        fs::write(device.join(attribute), format!("{value}\n")).unwrap();
    }
    device
}

#[test]
fn iphones_are_found_in_sysfs_and_put_in_their_carplay_configuration() {
    let root = std::env::temp_dir().join(format!("navbridge-carplay-usb-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let iphone = fake_device(
        &root,
        "1-1",
        &[
            ("idVendor", "05ac"),
            ("bNumConfigurations", "6"),
            ("bConfigurationValue", "4"),
            ("serial", "00008140-00012345ABCDEF01"),
        ],
    );
    fake_device(&root, "1-1:1.0", &[("bInterfaceClass", "06")]);
    fake_device(
        &root,
        "1-2",
        &[("idVendor", "18d1"), ("bNumConfigurations", "1")],
    );
    fake_device(
        &root,
        "1-3",
        &[("idVendor", "05ac"), ("bNumConfigurations", "4")],
    );
    fake_device(
        &root,
        "usb1",
        &[("idVendor", "1d6b"), ("bNumConfigurations", "1")],
    );

    let found = iphones(&root).unwrap();
    assert_eq!(
        found,
        vec![Iphone {
            sysfs: iphone.clone(),
            serial: Some("00008140-00012345ABCDEF01".into()),
            configuration: Some(DEFAULT_CONFIGURATION),
        }]
    );
    assert!(select(&found[0], CARPLAY_CONFIGURATION).unwrap());
    assert_eq!(
        fs::read_to_string(iphone.join("bConfigurationValue")).unwrap(),
        "6"
    );
    let switched = &iphones(&root).unwrap()[0];
    assert!(!select(switched, CARPLAY_CONFIGURATION).unwrap());
    fs::remove_dir_all(root).unwrap();
}

/// What the accessory wrote: markers and packets.
fn sent(link: &mut Link) -> Vec<Received> {
    Parser::default().push(&link.output())
}

fn packets(link: &mut Link) -> Vec<Packet> {
    sent(link)
        .into_iter()
        .filter_map(|received| match received {
            Received::Packet(packet) => Some(packet),
            Received::Detected => None,
        })
        .collect()
}

/// The iPhone's limits: smaller than the accessory's.
fn iphone_limits() -> Synchronization {
    Synchronization {
        max_outstanding: 2,
        max_packet_length: 64,
        retransmission_timeout: 1000,
        cumulative_ack_timeout: 50,
        max_retransmissions: 2,
        max_cumulative_acks: 2,
        ..Synchronization::accessory()
    }
}

fn from_iphone(control: u8, sequence: u8, acknowledged: u8, session: u8, data: &[u8]) -> Vec<u8> {
    Packet {
        control,
        sequence,
        acknowledged,
        session,
        data: data.to_vec(),
    }
    .encode()
}

/// A link up with the iPhone's limits, whose SYN was numbered 40.
fn up_link(now: Instant) -> Link {
    let mut link = Link::new(Synchronization::accessory(), now);
    link.receive(&DETECT, now).unwrap();
    let syn = from_iphone(SYN | ACK, 40, 0, 0, &iphone_limits().encode());
    assert_eq!(
        link.receive(&syn, now).unwrap(),
        [Event::Up(iphone_limits())]
    );
    link.output();
    link
}

#[test]
fn the_link_comes_up_with_the_iphones_limits() {
    let now = Instant::now();
    let mut link = Link::new(Synchronization::accessory(), now);
    assert_eq!(sent(&mut link), [Received::Detected]);
    // Sent again until echoed.
    link.poll(now + DETECT_INTERVAL).unwrap();
    assert_eq!(sent(&mut link), [Received::Detected]);
    assert!(link.receive(&DETECT, now).unwrap().is_empty());
    let syn = packets(&mut link);
    assert_eq!(
        (syn[0].control, syn[0].sequence, syn[0].session),
        (SYN, 0, 0)
    );
    assert_eq!(
        Synchronization::decode(&syn[0].data),
        Some(Synchronization::accessory())
    );
    assert!(!link.is_up());
    let answer = from_iphone(SYN | ACK, 40, 0, 0, &iphone_limits().encode());
    assert_eq!(
        link.receive(&answer, now).unwrap(),
        [Event::Up(iphone_limits())]
    );
    assert!(link.is_up());
    assert_eq!(
        packets(&mut link),
        [Packet {
            control: ACK,
            sequence: 0,
            acknowledged: 40,
            session: 0,
            data: Vec::new(),
        }]
    );
}

#[test]
fn an_iphone_that_skips_detection_gets_the_syn_anyway() {
    let now = Instant::now();
    let mut link = Link::new(Synchronization::accessory(), now);
    link.output();
    for tries in 1..DETECT_TRIES {
        link.poll(now + DETECT_INTERVAL * tries).unwrap();
        assert_eq!(sent(&mut link), [Received::Detected]);
    }
    link.poll(now + DETECT_INTERVAL * DETECT_TRIES).unwrap();
    assert_eq!(packets(&mut link)[0].control, SYN);
}

#[test]
fn an_iphone_that_sends_its_syn_first_gets_its_limits_back() {
    let now = Instant::now();
    let mut link = Link::new(Synchronization::accessory(), now);
    link.output();
    let syn = from_iphone(SYN, 7, 0, 0, &iphone_limits().encode());
    assert!(link.receive(&syn, now).unwrap().is_empty());
    let ours = packets(&mut link);
    assert_eq!((ours[0].control, ours[0].acknowledged), (SYN | ACK, 7));
    assert_eq!(
        Synchronization::decode(&ours[0].data),
        Some(iphone_limits())
    );
    assert_eq!(
        link.receive(&from_iphone(ACK, 7, 0, 0, &[]), now).unwrap(),
        [Event::Up(iphone_limits())]
    );
}

#[test]
fn an_unanswered_syn_ends_the_link() {
    let now = Instant::now();
    let mut link = Link::new(Synchronization::accessory(), now);
    link.receive(&DETECT, now).unwrap();
    let mut at = now;
    for _ in 1..SYN_TRIES {
        at += SYN_INTERVAL;
        link.poll(at).unwrap();
        assert_eq!(packets(&mut link)[0].control, SYN);
    }
    assert!(link.poll(at + SYN_INTERVAL).is_err());
}

#[test]
fn data_is_numbered_cut_to_the_iphones_packets_and_kept_to_its_window() {
    let now = Instant::now();
    let mut link = up_link(now);
    // 64-byte packets carry 54 bytes of data; two may be outstanding.
    link.send(CONTROL_SESSION, vec![7; 120], now);
    let shape = |packets: Vec<Packet>| -> Vec<(u8, u8, u8, usize)> {
        packets
            .iter()
            .map(|p| (p.sequence, p.acknowledged, p.session, p.data.len()))
            .collect()
    };
    assert_eq!(
        shape(packets(&mut link)),
        [(1, 40, CONTROL_SESSION, 54), (2, 40, CONTROL_SESSION, 54)]
    );
    // The rest waits for an acknowledgement.
    link.receive(&from_iphone(ACK, 40, 1, 0, &[]), now).unwrap();
    assert_eq!(shape(packets(&mut link)), [(3, 40, CONTROL_SESSION, 12)]);
}

#[test]
fn received_data_is_acknowledged_every_second_packet_or_after_a_while() {
    let now = Instant::now();
    let mut link = up_link(now);
    let one = from_iphone(ACK, 41, 0, CONTROL_SESSION, b"one");
    assert_eq!(
        link.receive(&one, now).unwrap(),
        [Event::Data {
            session: CONTROL_SESSION,
            data: b"one".to_vec()
        }]
    );
    assert!(packets(&mut link).is_empty());
    // The iPhone's cumulative acknowledgement timeout: 50 ms.
    link.poll(now + Duration::from_millis(50)).unwrap();
    let acknowledged = |link: &mut Link| packets(link).last().map(|p| (p.control, p.acknowledged));
    assert_eq!(acknowledged(&mut link), Some((ACK, 41)));
    link.receive(&from_iphone(ACK, 42, 0, CONTROL_SESSION, b"two"), now)
        .unwrap();
    let three = from_iphone(ACK, 43, 0, CONTROL_SESSION, b"three");
    link.receive(&three, now).unwrap();
    assert_eq!(acknowledged(&mut link), Some((ACK, 43)));
    // Sent again: acknowledged again, not delivered twice.
    assert!(link.receive(&three, now).unwrap().is_empty());
    assert_eq!(acknowledged(&mut link), Some((ACK, 43)));
}

#[test]
fn unacknowledged_packets_go_again_until_the_limit() {
    let now = Instant::now();
    let mut link = up_link(now);
    link.send(CONTROL_SESSION, b"hello".to_vec(), now);
    let original = packets(&mut link);
    // The iPhone's limits: after 1 s, twice.
    link.poll(now + Duration::from_millis(999)).unwrap();
    assert!(packets(&mut link).is_empty());
    link.poll(now + Duration::from_secs(1)).unwrap();
    assert_eq!(packets(&mut link), original);
    link.poll(now + Duration::from_secs(2)).unwrap();
    assert_eq!(packets(&mut link), original);
    assert!(link.poll(now + Duration::from_secs(3)).is_err());
}

#[test]
fn a_reset_ends_the_link() {
    let now = Instant::now();
    let mut link = up_link(now);
    assert!(link.receive(&from_iphone(RST, 41, 0, 0, &[]), now).is_err());
}

#[test]
fn control_messages_are_put_together_across_packets() {
    let one = Message::new(START_IDENTIFICATION, vec![]).encode();
    let two = Message::new(
        AUTHENTICATION_CERTIFICATE,
        vec![Parameter::bytes(0, &[1; 40])],
    )
    .encode();
    let bytes = [one.clone(), two.clone()].concat();
    let mut reassembler = Reassembler::default();
    let (first, rest) = bytes.split_at(10);
    assert_eq!(reassembler.push(first), [Message::decode(&one)]);
    assert_eq!(reassembler.push(rest), [Message::decode(&two)]);
    assert!(reassembler.push(&[0x12, 0x34, 0x56, 0x78])[0].is_err());
}

#[test]
fn messages_are_described_for_the_log() {
    let message = Message::new(
        CARPLAY_AVAILABILITY,
        vec![
            Parameter::string(1, "iPhone"),
            Parameter::u8(2, 1),
            Parameter::flag(3),
            Parameter::bytes(4, &[0xAB; 30]),
        ],
    );
    assert_eq!(
        describe(&message),
        format!(
            "CarPlayAvailability (0x4300) 1=\"iPhone\" 2=1 3=flag 4={}... (30 bytes)",
            "ab".repeat(24)
        )
    );
    assert_eq!(describe(&Message::new(0x1234, vec![])), "0x1234");
}

fn identity() -> Identity {
    Identity {
        name: "NavBridge-984B".into(),
        model: "NavBridge".into(),
        manufacturer: "NavBridge".into(),
        serial_number: "NavBridge-984B".into(),
        firmware_version: "0.1.0".into(),
        hardware_version: "1.0".into(),
        language: "en".into(),
    }
}

#[test]
fn identification_names_the_car_and_its_wireless_transports() {
    let bluetooth = [0x2C, 0xCF, 0x67, 0xE1, 0x98, 0x4D];
    let both = Offer {
        fixes: true,
        speed: true,
    };
    let message = Message::decode(&information(&identity(), bluetooth, both).encode()).unwrap();
    assert_eq!(message.id, IDENTIFICATION_INFORMATION);
    assert_eq!(
        message.parameter(NAME).and_then(Parameter::text),
        Some("NavBridge-984B")
    );
    for required in [
        MODEL_IDENTIFIER,
        MANUFACTURER,
        SERIAL_NUMBER,
        FIRMWARE_VERSION,
        HARDWARE_VERSION,
        POWER_PROVIDING_CAPABILITY,
        MAXIMUM_CURRENT_DRAWN_FROM_DEVICE,
        CURRENT_LANGUAGE,
        SUPPORTED_LANGUAGE,
    ] {
        assert!(
            message.parameter(required).is_some(),
            "parameter {required}"
        );
    }
    let ids = |id: u16| -> Vec<u16> {
        message
            .parameter(id)
            .unwrap()
            .data
            .chunks(2)
            .map(|id| u16::from_be_bytes([id[0], id[1]]))
            .collect()
    };
    assert_eq!(
        ids(MESSAGES_SENT_BY_ACCESSORY),
        [&SENT[..], &LOCATION_SENT].concat()
    );
    assert_eq!(
        ids(MESSAGES_RECEIVED_FROM_DEVICE),
        [&RECEIVED[..], &LOCATION_RECEIVED].concat()
    );
    let members = |id: u16| message.parameter(id).unwrap().members().unwrap();
    // The car's position, before the wireless CarPlay transport: fix data
    // and the recommended minimum, as LIVI offers them, and the car's speed.
    let location: Vec<_> = members(LOCATION_INFORMATION_COMPONENT)
        .iter()
        .map(|p| (p.id, p.data.clone()))
        .collect();
    assert_eq!(
        location,
        [
            (0, LOCATION_COMPONENT.to_be_bytes().to_vec()),
            (1, b"NavBridge-984B\0".to_vec()),
            (17, vec![]),
            (18, vec![]),
            (20, vec![])
        ]
    );
    // The I-Bus without a receiver: the speed only.
    let speed = Offer {
        fixes: false,
        speed: true,
    };
    let speed = Message::decode(&information(&identity(), bluetooth, speed).encode()).unwrap();
    let flags: Vec<u16> = speed
        .parameter(LOCATION_INFORMATION_COMPONENT)
        .unwrap()
        .members()
        .unwrap()
        .iter()
        .map(|p| p.id)
        .collect();
    assert_eq!(flags, [0, 1, 20]);
    let order: Vec<u16> = message.parameters.iter().map(|p| p.id).collect();
    assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{order:?}");
    let bluetooth_component = members(BLUETOOTH_TRANSPORT_COMPONENT);
    assert_eq!(
        bluetooth_component.iter().map(|p| p.id).collect::<Vec<_>>(),
        [0, 1, 2, 3]
    );
    assert_eq!(bluetooth_component[3].data, bluetooth);
    let wireless: Vec<_> = members(WIRELESS_CARPLAY_TRANSPORT_COMPONENT)
        .iter()
        .map(|p| (p.id, p.data.len()))
        .collect();
    assert_eq!(wireless, [(0, 2), (1, 17), (2, 0), (4, 0)]);

    // Without the location: neither its component nor its messages.
    let without =
        Message::decode(&information(&identity(), bluetooth, Offer::default()).encode()).unwrap();
    assert!(without.parameter(LOCATION_INFORMATION_COMPONENT).is_none());
    let ids = |id: u16| without.parameter(id).unwrap().data.clone();
    assert_eq!(ids(MESSAGES_SENT_BY_ACCESSORY).len(), SENT.len() * 2);
    assert_eq!(ids(MESSAGES_RECEIVED_FROM_DEVICE).len(), RECEIVED.len() * 2);
}

#[test]
fn a_refused_location_is_left_out_of_the_identification_sent_again() {
    let chip = Coprocessor::new(FakeChip::new(b"certificate")).unwrap();
    let offer = Offer {
        fixes: true,
        speed: true,
    };
    let mut controller = Controller::new(chip, identity(), [1, 2, 3, 4, 5, 6], offer);
    let down = FakeHotspot::down();
    let mut handle = |id: u16, parameters: Vec<Parameter>| {
        controller
            .handle(&Message::new(id, parameters), &down)
            .unwrap()
    };
    let (reply, _) = handle(START_IDENTIFICATION, vec![]);
    assert!(reply
        .unwrap()
        .parameter(LOCATION_INFORMATION_COMPONENT)
        .is_some());
    // Refused, by its component or by one of its messages: sent again
    // without it, once.
    let (reply, note) = handle(
        IDENTIFICATION_REJECTED,
        vec![Parameter::bytes(MESSAGES_SENT_BY_ACCESSORY, &[0xFF, 0xFB])],
    );
    let reply = reply.unwrap();
    assert_eq!(reply.id, IDENTIFICATION_INFORMATION);
    assert!(reply.parameter(LOCATION_INFORMATION_COMPONENT).is_none());
    assert_eq!(
        note,
        Note::IdentificationResent(vec!["messages sent by the accessory (0xFFFB)".into()])
    );
    let (reply, note) = handle(
        IDENTIFICATION_REJECTED,
        vec![Parameter::flag(LOCATION_INFORMATION_COMPONENT)],
    );
    assert!(reply.is_none());
    assert_eq!(
        note,
        Note::IdentificationRejected(vec!["location information component".into()])
    );
    // A later StartIdentification keeps it out.
    let (reply, _) = handle(START_IDENTIFICATION, vec![]);
    assert!(reply
        .unwrap()
        .parameter(LOCATION_INFORMATION_COMPONENT)
        .is_none());
}

#[test]
fn the_iphone_gets_the_sentences_it_asks_for() {
    let chip = Coprocessor::new(FakeChip::new(b"certificate")).unwrap();
    let offer = Offer {
        fixes: true,
        speed: true,
    };
    let mut controller = Controller::new(chip, identity(), [1, 2, 3, 4, 5, 6], offer);
    let up = FakeHotspot::up();
    let gga = "$GPGGA,123519.00,4807.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,*69";
    let rmc = "$GNRMC,123519.00,A,4807.038,N,01131.000,E,022.4,084.4,230326,,,A*45";
    let gsv = "$GPGSV,1,1,00,1*64";
    let speed = "$PASCD,17877.092,C,P,0,2,0.00,0.000,0.16,0.000*54";
    // Not asked for: nothing goes.
    assert!(!controller.wants_location());
    assert_eq!(controller.location(gga), None);
    // Fix data only.
    let start = |flags: &[u16]| {
        Message::new(
            START_LOCATION_INFORMATION,
            flags.iter().map(|flag| Parameter::flag(*flag)).collect(),
        )
    };
    assert_eq!(
        controller.handle(&start(&[1]), &up).unwrap(),
        (None, Note::LocationStarted(vec!["GGA"]))
    );
    assert!(controller.wants_location());
    let sent = controller.location(gga).unwrap();
    assert_eq!(sent.id, LOCATION_INFORMATION);
    assert_eq!(sent.parameter(0).and_then(Parameter::text), Some(gga));
    assert_eq!(Message::decode(&sent.encode()).unwrap(), sent);
    assert_eq!(controller.location(rmc), None);
    assert_eq!(controller.location(speed), None);
    // Both, whatever the talker, and the car's speed; the satellites in view
    // are not offered.
    assert_eq!(
        controller.handle(&start(&[1, 2, 3, 4]), &up).unwrap(),
        (None, Note::LocationStarted(vec!["GGA", "RMC", "PASCD"]))
    );
    assert!(controller.location(rmc).is_some());
    let sent = controller.location(speed).unwrap();
    assert_eq!(sent.parameter(0).and_then(Parameter::text), Some(speed));
    assert_eq!(controller.location(gsv), None);
    // Stopped.
    let stop = Message::new(STOP_LOCATION_INFORMATION, vec![]);
    assert_eq!(
        controller.handle(&stop, &up).unwrap(),
        (None, Note::LocationStopped)
    );
    assert!(!controller.wants_location());
    assert_eq!(controller.location(gga), None);
}

#[test]
fn the_receivers_sentences_are_kept_for_the_links() {
    use crate::services::carplay::location::{kind, Location};
    use crate::services::gnss::GnssUpdate;

    assert_eq!(kind("$GPGGA,1*00"), Some("GGA"));
    assert_eq!(kind("$GNRMC,1*00"), Some("RMC"));
    assert_eq!(kind("$GPGSV,1*00"), None);
    assert_eq!(kind("GPGGA"), None);
    assert_eq!(kind("$PASCD,1.000,C,D,0,1,0.00,0.000*00"), Some("PASCD"));
    assert_eq!(kind("$PGRMZ,1*00"), None);
    let location = Location::default();
    assert_eq!(location.since(0), (vec![], 0));
    // Only the types offered.
    location.push("$GPGSV,1,1,00,1*64");
    location.push("$GPGGA,1*00\r\n");
    location.push("$GPRMC,1*00");
    assert_eq!(
        location.since(0),
        (
            vec!["$GPGGA,1*00".to_string(), "$GPRMC,1*00".to_string()],
            2
        )
    );
    // A link takes those after the last it took.
    let seen = location.latest();
    location.push("$GPGGA,2*00");
    assert_eq!(location.since(seen), (vec!["$GPGGA,2*00".to_string()], 3));
    assert_eq!(location.since(3), (vec![], 3));
    // A link far behind gets the latest ones only.
    for n in 0..100 {
        location.push(&format!("$GPGGA,{n}*00"));
    }
    let (sentences, latest) = location.since(0);
    assert_eq!(latest, 103);
    assert_eq!(sentences.len(), 32);
    assert_eq!(sentences.last().unwrap(), "$GPGGA,99*00");
    // The GNSS service's updates: whether a receiver is connected, which
    // decides whether an iPhone connecting is offered the position, and its
    // sentences.
    assert_eq!(location.offer(), Offer::default());
    location.update(&GnssUpdate::Receiver(true));
    assert!(location.offer().fixes);
    location.update(&GnssUpdate::Nmea("$GNGGA,4*00".into()));
    assert_eq!(location.since(103), (vec!["$GNGGA,4*00".to_string()], 104));
    location.update(&GnssUpdate::Receiver(false));
    assert!(!location.offer().fixes);
}

#[test]
fn the_iphone_gets_the_ibus_speed_while_no_fresh_fix_carries_one() {
    use crate::services::carplay::location::{vehicle_speed, Location};
    use crate::services::gnss::{Fix, GnssUpdate};
    use navbridge_common::VehicleSnapshot;

    // Apple's sentence, as a CarPlay head unit sends it.
    assert_eq!(
        vehicle_speed(17877.092, 'P', &[(0.0, 0.0), (0.16, 0.0)]),
        "$PASCD,17877.092,C,P,0,2,0.00,0.000,0.16,0.000*54"
    );
    let location = Location::default();
    let start = Instant::now();
    let at = |seconds: f64| start + Duration::from_secs_f64(seconds);
    let car = |kmh: Option<u16>, reverse: bool| VehicleSnapshot {
        interface: true,
        speed_kmh: kmh,
        reverse: Some(reverse),
        ..Default::default()
    };
    let fix = |speed: Option<f64>| {
        GnssUpdate::Fix(Fix {
            latitude: 48.1173,
            longitude: 11.516_667,
            accuracy: None,
            altitude: None,
            speed,
            bearing: None,
        })
    };
    // The new sentences' gear, sample count, offset and speed in m/s; their
    // time is the feed's own.
    let mut seen = 0;
    let mut new = || {
        let (sentences, latest) = location.since(seen);
        seen = latest;
        sentences
            .iter()
            .map(|sentence| {
                let fields: Vec<&str> = sentence.split(['*', ',']).collect();
                assert_eq!((fields[0], fields[2], fields[4]), ("$PASCD", "C", "0"));
                fields[3..8]
                    .iter()
                    .filter(|field| **field != "0")
                    .copied()
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .collect::<Vec<_>>()
    };

    // The I-Bus not read: nothing offered, nothing sent.
    location.set_vehicle_at(
        &VehicleSnapshot {
            speed_kmh: Some(50),
            ..Default::default()
        },
        at(0.5),
    );
    assert!(!location.offer().speed);
    assert!(new().is_empty());
    // Read, without a receiver: offered, and each snapshot's speed goes.
    location.set_vehicle_at(&car(Some(50), false), at(1.0));
    assert!(location.offer().speed);
    assert_eq!(new(), ["D,1,0.00,13.889"]);
    // A fix with a speed: the receiver's speed stands for the car's while it
    // is under 2 seconds old.
    location.update_at(&fix(Some(13.0)), at(2.0));
    location.set_vehicle_at(&car(Some(50), false), at(3.5));
    assert!(new().is_empty());
    location.set_vehicle_at(&car(Some(50), false), at(4.0));
    assert_eq!(new(), ["D,1,0.00,13.889"]);
    // A fix without one does not.
    location.update_at(&fix(None), at(4.5));
    location.set_vehicle_at(&car(Some(4), true), at(5.0));
    assert_eq!(new(), ["R,1,0.00,1.111"], "in reverse");
    // The speed unknown: nothing goes.
    location.set_vehicle_at(&car(None, false), at(5.5));
    assert!(new().is_empty());
}

#[test]
fn the_accessory_authenticates_identifies_and_gives_the_hotspot() {
    let chip = Coprocessor::new(FakeChip::new(b"certificate")).unwrap();
    let mut controller = Controller::new(chip, identity(), [1, 2, 3, 4, 5, 6], Offer::default());
    let down = FakeHotspot::down();
    let mut handle = |id: u16, parameters: Vec<Parameter>| {
        controller
            .handle(&Message::new(id, parameters), &down)
            .unwrap()
    };
    let (reply, note) = handle(REQUEST_AUTHENTICATION_CERTIFICATE, vec![]);
    assert_eq!(note, Note::CertificateSent);
    assert_eq!(reply.unwrap().parameter(0).unwrap().data, b"certificate");
    let (reply, note) = handle(
        REQUEST_AUTHENTICATION_CHALLENGE_RESPONSE,
        vec![Parameter::bytes(0, &[1, 2, 3])],
    );
    assert_eq!(note, Note::ChallengeSigned);
    assert_eq!(reply.unwrap().parameter(0).unwrap().data, [3, 2, 1]);
    assert_eq!(
        handle(AUTHENTICATION_SUCCEEDED, vec![]),
        (None, Note::Authenticated)
    );
    let (reply, note) = handle(START_IDENTIFICATION, vec![]);
    assert_eq!(note, Note::IdentificationSent);
    let reply = reply.unwrap();
    assert_eq!(reply.id, IDENTIFICATION_INFORMATION);
    // Neither a receiver nor the I-Bus when the iPhone connected: no
    // position, as for Android Auto.
    assert!(reply.parameter(LOCATION_INFORMATION_COMPONENT).is_none());
    assert_eq!(
        handle(
            IDENTIFICATION_REJECTED,
            vec![
                Parameter::flag(MESSAGES_RECEIVED_FROM_DEVICE),
                Parameter::bytes(MESSAGES_SENT_BY_ACCESSORY, &[0x43, 0x01, 0x57, 0x03]),
                Parameter::bytes(99, &[0xAB])
            ]
        ),
        (
            None,
            Note::IdentificationRejected(vec![
                "messages received from the iPhone".into(),
                "messages sent by the accessory (0x4301 0x5703)".into(),
                "parameter 99 (ab)".into()
            ])
        )
    );
    assert_eq!(
        handle(IDENTIFICATION_ACCEPTED, vec![]),
        (None, Note::Identified)
    );
    assert_eq!(
        handle(CARPLAY_AVAILABILITY, vec![]),
        (None, Note::Other("CarPlayAvailability (0x4300)".into()))
    );
    assert_eq!(
        handle(REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION, vec![]),
        (None, Note::WifiUnavailable("not asked".into()))
    );
    let request = Message::new(REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION, vec![]);
    let (reply, note) = controller.handle(&request, &FakeHotspot::up()).unwrap();
    assert_eq!(
        note,
        Note::WifiSent {
            ssid: "NavBridge-984B".into(),
            channel: 36
        }
    );
    let reply = reply.unwrap();
    assert_eq!(reply.id, ACCESSORY_WIFI_CONFIGURATION_INFORMATION);
    assert_eq!(
        reply
            .parameters
            .iter()
            .map(|p| (p.id, p.data.clone()))
            .collect::<Vec<_>>(),
        [
            (1, b"NavBridge-984B\0".to_vec()),
            (2, b"secret-pass\0".to_vec()),
            (3, vec![2]),
            (4, vec![36])
        ]
    );
}

/// The hotspot as the controller asks it: its network and the receiver, or
/// why not.
struct FakeHotspot {
    network: Result<WifiConfiguration, String>,
    session: Result<StartSession, String>,
    /// The receiver's connections.
    connected: usize,
    /// An Android phone took the projection since the link opened.
    held: bool,
}

impl FakeHotspot {
    fn down() -> Self {
        Self {
            network: Err("not asked".into()),
            session: Err("not listening".into()),
            connected: 0,
            held: false,
        }
    }

    fn up() -> Self {
        let start = start_session();
        Self {
            network: Ok(start.network.clone()),
            session: Ok(start),
            connected: 0,
            held: false,
        }
    }
}

impl Hotspot for FakeHotspot {
    fn network(&self) -> Result<WifiConfiguration, String> {
        self.network.clone()
    }

    fn session(&self, _restart: &Restart) -> Result<StartSession, String> {
        self.session.clone()
    }

    fn busy(&self) -> bool {
        self.connected > 0
    }

    fn held(&self) -> bool {
        self.held
    }
}

fn start_session() -> StartSession {
    StartSession {
        network: WifiConfiguration {
            ssid: "NavBridge-984B".into(),
            passphrase: "secret-pass".into(),
            channel: 36,
        },
        address: "fe80::8aa2:9eff:fe53:8517".into(),
        port: 7000,
        device_id: "88:A2:9E:53:85:17".into(),
        public_key: "ab".repeat(32),
        source_version: "320.17".into(),
    }
}

#[test]
fn wireless_availability_sends_the_iphone_to_the_receiver_each_time_it_has_no_session() {
    let chip = Coprocessor::new(FakeChip::new(b"certificate")).unwrap();
    let mut controller = Controller::new(chip, identity(), [1, 2, 3, 4, 5, 6], Offer::default());
    // As an iPhone sends it: wired, then wireless, each available or not,
    // with the transport's identifier.
    let availability = |wireless: u8| {
        Message::new(
            CARPLAY_AVAILABILITY,
            vec![
                Parameter::group(
                    0,
                    &[
                        Parameter::u8(0, 1),
                        Parameter::string(1, "00008020001A31DE3433002E"),
                    ],
                ),
                Parameter::group(
                    1,
                    &[
                        Parameter::u8(0, wireless),
                        Parameter::string(1, "14:60:cb:65:1a:74"),
                    ],
                ),
            ],
        )
    };
    let not_started = |(reply, note): (Option<Message>, Note)| {
        reply.is_none()
            && matches!(note, Note::Other(text) if text.starts_with("CarPlayAvailability"))
    };
    let (down, up) = (FakeHotspot::down(), FakeHotspot::up());

    // Wired only: nothing to start.
    assert!(not_started(
        controller.handle(&availability(0), &up).unwrap()
    ));
    // The receiver is not up: said, and tried again the next time.
    assert_eq!(
        controller.handle(&availability(1), &down).unwrap(),
        (None, Note::SessionUnavailable("not listening".into()))
    );
    let (reply, note) = controller.handle(&availability(1), &up).unwrap();
    assert_eq!(
        note,
        Note::SessionStarted {
            address: "fe80::8aa2:9eff:fe53:8517".into(),
            port: 7000,
            again: false,
            display_change: false,
        }
    );
    let reply = reply.unwrap();
    assert_eq!(reply.id, CARPLAY_START_SESSION);
    assert_eq!(Message::decode(&reply.encode()).unwrap(), reply);
    let flat = |parameters: &[Parameter]| {
        parameters
            .iter()
            .map(|p| (p.id, p.data.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        flat(&reply.parameter(1).unwrap().members().unwrap()),
        [
            (0, b"NavBridge-984B\0".to_vec()),
            (1, b"secret-pass\0".to_vec()),
            (2, vec![36]),
            (3, b"fe80::8aa2:9eff:fe53:8517\0".to_vec())
        ]
    );
    assert_eq!(
        flat(&reply.parameters[1..]),
        [
            (2, 7000u32.to_be_bytes().to_vec()),
            (3, b"88:A2:9E:53:85:17\0".to_vec()),
            (4, format!("{}\0", "ab".repeat(32)).into_bytes()),
            (5, b"320.17\0".to_vec()),
            // No mutual authentication, though the fake chip is a 3.0 one:
            // the receiver takes only the classic auth-setup.
        ]
    );
    // Nothing waits: the idle link sends nothing.
    assert_eq!(controller.poll(&up), None);
    // The iPhone says so again while a session still runs at the receiver,
    // as a lost one waits out its silence: the start goes once it has ended.
    let running = FakeHotspot {
        connected: 1,
        ..FakeHotspot::up()
    };
    assert_eq!(
        controller.handle(&availability(1), &running).unwrap(),
        (None, Note::SessionWaits)
    );
    assert_eq!(controller.poll(&running), None);
    let (reply, note) = controller.poll(&up).unwrap();
    assert_eq!(reply.unwrap().id, CARPLAY_START_SESSION);
    assert!(matches!(note, Note::SessionStarted { again: true, .. }));
    assert_eq!(controller.poll(&up), None);
    // A session refused or lost with the link still up: the iPhone says so
    // again, and is started again at once.
    let (reply, note) = controller.handle(&availability(1), &up).unwrap();
    assert_eq!(reply.unwrap().id, CARPLAY_START_SESSION);
    assert!(matches!(note, Note::SessionStarted { again: true, .. }));
    // Wired only, still nothing to start.
    assert!(not_started(
        controller.handle(&availability(0), &up).unwrap()
    ));
    // An Android phone took the projection: the iPhone's session waits for
    // it to leave, though no session runs at the receiver.
    let held = FakeHotspot {
        held: true,
        ..FakeHotspot::up()
    };
    assert_eq!(
        controller.handle(&availability(1), &held).unwrap(),
        (None, Note::SessionHeld)
    );
    assert_eq!(controller.poll(&held), None);
    let (reply, note) = controller.poll(&up).unwrap();
    assert_eq!(reply.unwrap().id, CARPLAY_START_SESSION);
    assert!(matches!(note, Note::SessionStarted { again: true, .. }));
}

#[test]
fn the_long_term_key_is_made_once_then_kept() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("navbridge-carplay-key-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let path = dir.join("state/carplay-key.json");

    let made = LongTermKey::load_or_create(&path).unwrap();
    let public = made.public_hex();
    assert_eq!(made.public().len(), 32);
    assert_eq!(public.len(), 64);
    assert!(public
        .chars()
        .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)));
    let id = made.pairing_id.clone();
    assert_eq!(id.len(), 36);
    assert_eq!(id.matches('-').count(), 4);
    assert_eq!(&id[14..15], "4");
    let kept = LongTermKey::load_or_create(&path).unwrap();
    assert_eq!((kept.public_hex(), kept.pairing_id), (public, id));
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // RFC 8032's first Ed25519 test key.
    let rfc = r#"{"private_key":"9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60","pairing_id":"X"}"#;
    fs::write(&path, rfc).unwrap();
    assert_eq!(
        LongTermKey::load_or_create(&path).unwrap().public_hex(),
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
    );
    fs::write(&path, "{}").unwrap();
    assert!(LongTermKey::load_or_create(&path).is_err());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn forget_removes_only_the_selected_iphones_keys_even_after_restart() {
    let dir = std::env::temp_dir().join(format!("navbridge-carplay-forget-{}", std::process::id()));
    let path = dir.join("carplay-key.json");
    let (a, b) = ("/org/bluez/hci0/dev_A", "/org/bluez/hci0/dev_B");
    assert!(LongTermKey::load(&path).unwrap().is_none());
    assert!(!path.exists());
    let key = LongTermKey::load_or_create(&path).unwrap();
    key.pair("first", &[1; 32], a).unwrap();
    key.pair("second", &[2; 32], b).unwrap();
    key.pair("first-again", &[3; 32], a).unwrap();
    assert!(key.pair("second", &[4; 32], a).is_err());
    assert!(key.verified("second", &[2; 32], a).is_err());

    // The menu also works with wireless mode off and after a restart.
    let car = super::Accessory::new(
        super::CarPlayConfig::default(),
        None,
        "NavBridge".into(),
        &path,
    );
    assert!(!car.forget("/org/bluez/hci0/dev_ANDROID").unwrap());
    assert!(car.forget(a).unwrap());
    assert!(!car.forget(a).unwrap());
    let reloaded = LongTermKey::load(&path).unwrap().unwrap();
    assert_eq!(reloaded.public(), key.public());
    assert_eq!(reloaded.pairing_id, key.pairing_id);
    for saved in [car.key.as_ref().unwrap().as_ref(), &reloaded] {
        assert!(saved.paired("first").is_none());
        assert!(saved.paired("first-again").is_none());
        assert_eq!(saved.paired("second"), Some(vec![2; 32]));
        assert!(saved.verified("first", &[1; 32], a).is_err());
    }
    // A write failure must not partially remove a key or its owner.
    fs::create_dir(path.with_extension("tmp")).unwrap();
    assert!(reloaded.forget(b).is_err());
    assert_eq!(reloaded.paired("second"), Some(vec![2; 32]));
    fs::remove_dir(path.with_extension("tmp")).unwrap();
    assert!(reloaded.forget(b).unwrap());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_receiver_reads_the_iphones_requests_and_announces_itself() {
    let bytes = b"GET /info RTSP/1.0\r\nCSeq: 0\r\nUser-Agent: AirPlay/770.8.1\r\n\r\n\
                  POST /pair-verify RTSP/1.0\r\nCSeq: 1\r\nContent-Length: 4\r\n\r\n\x01\x00\x00\x00";
    let mut reader = io::BufReader::new(&bytes[..]);
    let first = read_request(&mut reader).unwrap().unwrap();
    assert_eq!(
        (
            first.method.as_str(),
            first.path.as_str(),
            first.protocol.as_str()
        ),
        ("GET", "/info", "RTSP/1.0")
    );
    assert_eq!(first.header("cseq"), Some("0"));
    assert_eq!(
        first.describe(),
        "GET /info RTSP/1.0; CSeq: 0; User-Agent: AirPlay/770.8.1"
    );
    let second = read_request(&mut reader).unwrap().unwrap();
    assert_eq!(second.body, [1, 0, 0, 0]);
    assert_eq!(
        second.describe(),
        "POST /pair-verify RTSP/1.0; CSeq: 1; Content-Length: 4; body 4 bytes: 01000000"
    );
    assert_eq!(read_request(&mut reader).unwrap(), None);
    // Not a request: the error shows what came.
    let mut binary = io::BufReader::new(&[0xFF, 0x55, 0x02, b'\n'][..]);
    let error = read_request(&mut binary).unwrap_err().to_string();
    assert!(error.contains("ff55020a"), "{error}");
    let mut cut = io::BufReader::new(&b"GET /info RTSP/1.0\r\nCSeq: 0\r\n"[..]);
    assert!(read_request(&mut cut).is_err());

    let announcement = Announcement {
        name: "NavBridge-984B".into(),
        interface: "wlan0".into(),
        device_id: "88:A2:9E:53:85:17".into(),
        public_key: "ab".repeat(32),
        pairing_id: "6F1E0C2A-0000-4000-8000-000000000000".into(),
        bluetooth: None,
    };
    let txt = announcement.txt();
    assert_eq!(txt[0], "deviceid=88:A2:9E:53:85:17");
    for entry in [
        "features=0x44540380,0x61".to_string(),
        "srcvers=320.17".to_string(),
        "pi=6F1E0C2A-0000-4000-8000-000000000000".into(),
        format!("pk={}", "ab".repeat(32)),
    ] {
        assert!(txt.contains(&entry), "{txt:?}");
    }
}

#[test]
fn a_read_on_the_iap2_link_waits_even_on_a_non_blocking_socket() {
    use super::bluetooth::{wait_on_reads, POLL};
    use std::io::Read;
    use std::os::unix::net::UnixStream;

    // As BlueZ hands it over: without the wait, the read comes back at once
    // and the iAP2 loop spins on a whole core.
    let (mut link, _iphone) = UnixStream::pair().unwrap();
    link.set_nonblocking(true).unwrap();
    wait_on_reads(&link).unwrap();
    let start = Instant::now();
    let e = link.read(&mut [0u8; 8]).unwrap_err();
    assert!(matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    ));
    assert!(start.elapsed() >= POLL / 2, "{:?}", start.elapsed());
}

/// Pairing and the encrypted channel, against the iPhone's side written here
/// apart from the car's.
mod pairing_and_channel {
    use std::fs;
    use std::io::{BufReader, Read};

    use crate::services::carplay::channel::{Opener, Sealer, MAX_FRAME};
    use crate::services::carplay::crypto::*;
    use crate::services::carplay::keys::LongTermKey;
    use crate::services::carplay::pairing::*;
    use crate::services::carplay::receiver::{read_request, response};
    use crate::services::carplay::srp;
    use openssl::bn::{BigNum, BigNumContext};
    use openssl::pkey::PKey;

    const IPHONE: &str = "0E3C2D4B-1111-4222-8333-444455556666";
    const DEVICE: &str = "/org/bluez/hci0/dev_00_11_22_33_44_55";

    /// The iPhone's SRP for the car's salt and B: its A, its proof M1, and
    /// the session key K.
    fn iphone_srp(salt: &[u8], b: &[u8], code: &str) -> (Vec<u8>, [u8; 64], [u8; 64]) {
        let mut context = BigNumContext::new().unwrap();
        let n = BigNum::get_rfc3526_prime_3072().unwrap();
        let g = BigNum::from_u32(5).unwrap();
        let a = BigNum::from_slice(&[7u8; 32]).unwrap();
        let mut big_a = BigNum::new().unwrap();
        big_a.mod_exp(&g, &a, &n, &mut context).unwrap();
        let big_a = srp::pad(&big_a).unwrap();
        // u = H(A | B), x = H(salt | H(I ":" P)), k = H(N | pad(g))
        let u = BigNum::from_slice(&sha512(&[&big_a, b])).unwrap();
        let credentials = format!("Pair-Setup:{code}");
        let inner = sha512(&[credentials.as_bytes()]);
        let x = BigNum::from_slice(&sha512(&[salt, &inner])).unwrap();
        let k = sha512(&[&n.to_vec(), &srp::pad(&g).unwrap()]);
        let k = BigNum::from_slice(&k).unwrap();
        // S = (B - k g^x)^(a + u x)
        let (mut gx, mut kgx, mut base) = (
            BigNum::new().unwrap(),
            BigNum::new().unwrap(),
            BigNum::new().unwrap(),
        );
        gx.mod_exp(&g, &x, &n, &mut context).unwrap();
        kgx.mod_mul(&k, &gx, &n, &mut context).unwrap();
        let big_b = BigNum::from_slice(b).unwrap();
        base.mod_sub(&big_b, &kgx, &n, &mut context).unwrap();
        let (mut ux, mut exponent, mut s) = (
            BigNum::new().unwrap(),
            BigNum::new().unwrap(),
            BigNum::new().unwrap(),
        );
        ux.checked_mul(&u, &x, &mut context).unwrap();
        exponent.checked_add(&a, &ux).unwrap();
        s.mod_exp(&base, &exponent, &n, &mut context).unwrap();
        let key = sha512(&[&s.to_vec()]);
        let mixed: Vec<u8> = sha512(&[&n.to_vec()])
            .iter()
            .zip(sha512(&[&g.to_vec()]))
            .map(|(n, g)| n ^ g)
            .collect();
        let m1 = sha512(&[&mixed, &sha512(&[b"Pair-Setup"]), salt, &big_a, b, &key]);
        (big_a, m1, key)
    }

    #[test]
    fn long_values_are_cut_into_items_and_put_back_together() {
        let long = vec![0xAB; 300];
        let bytes = encode(&[(PUBLIC_KEY, &long), (STATE, &[2]), (IDENTIFIER, b"")]);
        assert_eq!(bytes.len(), 2 + 255 + 2 + 45 + 3 + 2);
        assert_eq!(&bytes[..2], [PUBLIC_KEY, 255]);
        assert_eq!(&bytes[257..259], [PUBLIC_KEY, 45]);
        assert_eq!(
            decode(&bytes).unwrap(),
            vec![(PUBLIC_KEY, long), (STATE, vec![2]), (IDENTIFIER, vec![])]
        );
        // Two short items of a type stay two.
        assert_eq!(decode(&[1, 1, b'a', 1, 1, b'b']).unwrap().len(), 2);
        assert!(decode(&[1, 5, b'a']).is_err());
    }

    #[test]
    fn an_iphone_pairs_then_verifies_and_gets_crossed_channel_keys() {
        let dir =
            std::env::temp_dir().join(format!("navbridge-carplay-pairing-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("carplay-key.json");
        let car = LongTermKey::load_or_create(&path).unwrap();

        // A wrong setup code is refused at step 3, and pair-setup starts again.
        let mut setup = PairSetup::default();
        let (m2, _) = setup.handle(&encode(&[(METHOD, &[0]), (STATE, &[1])]), &car, DEVICE);
        let m2 = decode(&m2).unwrap();
        let (a, m1, _) = iphone_srp(
            find(&m2, SALT).unwrap(),
            find(&m2, PUBLIC_KEY).unwrap(),
            "1234",
        );
        let (m4, progress) = setup.handle(
            &encode(&[(STATE, &[3]), (PUBLIC_KEY, &a), (PROOF, &m1)]),
            &car,
            DEVICE,
        );
        assert!(matches!(progress, Progress::Refused(_)), "{progress:?}");
        assert_eq!(
            decode(&m4).unwrap(),
            vec![(STATE, vec![4]), (ERROR, vec![2])]
        );

        // M1 to M4: SRP with 3939.
        let (m2, progress) = setup.handle(&encode(&[(METHOD, &[0]), (STATE, &[1])]), &car, DEVICE);
        assert_eq!(progress, Progress::Step(2));
        let m2 = decode(&m2).unwrap();
        let (salt, b) = (find(&m2, SALT).unwrap(), find(&m2, PUBLIC_KEY).unwrap());
        assert_eq!((salt.len(), b.len()), (16, 384));
        let (a, m1, key) = iphone_srp(salt, b, "3939");
        let (m4, progress) = setup.handle(
            &encode(&[(STATE, &[3]), (PUBLIC_KEY, &a), (PROOF, &m1)]),
            &car,
            DEVICE,
        );
        assert_eq!(progress, Progress::Step(4));
        assert_eq!(
            find(&decode(&m4).unwrap(), PROOF).unwrap(),
            sha512(&[&a, &m1, &key])
        );

        // M5 to M6: the long-term keys, each signed.
        let iphone_key = PKey::generate_ed25519().unwrap();
        let iphone_public = iphone_key.raw_public_key().unwrap();
        let id = IPHONE.as_bytes();
        let encrypt =
            hkdf_sha512(&key, "Pair-Setup-Encrypt-Salt", "Pair-Setup-Encrypt-Info").unwrap();
        let signed = hkdf_sha512(
            &key,
            "Pair-Setup-Controller-Sign-Salt",
            "Pair-Setup-Controller-Sign-Info",
        )
        .unwrap();
        let signature =
            sign_ed25519(&iphone_key, &[&signed[..], id, &iphone_public].concat()).unwrap();
        let inner = encode(&[
            (IDENTIFIER, id),
            (PUBLIC_KEY, &iphone_public),
            (SIGNATURE, &signature),
        ]);
        let sealed = seal(&encrypt, &label_nonce("PS-Msg05"), &[], &inner).unwrap();
        let (m6, progress) = setup.handle(
            &encode(&[(STATE, &[5]), (ENCRYPTED_DATA, &sealed)]),
            &car,
            DEVICE,
        );
        assert_eq!(progress, Progress::Paired(IPHONE.into()));
        let m6 = decode(&m6).unwrap();
        assert_eq!(find(&m6, STATE), Some(&[6][..]));
        let sealed = find(&m6, ENCRYPTED_DATA).unwrap();
        let inner =
            decode(&open(&encrypt, &label_nonce("PS-Msg06"), &[], sealed).unwrap()).unwrap();
        let (car_id, car_public) = (
            find(&inner, IDENTIFIER).unwrap(),
            find(&inner, PUBLIC_KEY).unwrap(),
        );
        assert_eq!(
            (car_id, car_public),
            (car.pairing_id.as_bytes(), &car.public()[..])
        );
        let signed = hkdf_sha512(
            &key,
            "Pair-Setup-Accessory-Sign-Salt",
            "Pair-Setup-Accessory-Sign-Info",
        )
        .unwrap();
        let message = [&signed[..], car_id, car_public].concat();
        assert!(verify_ed25519(
            car_public,
            &message,
            find(&inner, SIGNATURE).unwrap()
        ));
        // Kept: the car loaded again knows the iPhone.
        let reloaded = LongTermKey::load_or_create(&path).unwrap();
        assert_eq!(reloaded.paired(IPHONE), Some(iphone_public.clone()));
        // Simulate an existing install with no Bluetooth association.
        let mut old: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(old["devices"][IPHONE], DEVICE);
        old.as_object_mut().unwrap().remove("devices");
        fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
        let car = LongTermKey::load_or_create(&path).unwrap();
        assert!(!car.forget(DEVICE).unwrap());

        // Pair-verify, M1 to M4.
        let verify_with = |iphone_key: &PKey<openssl::pkey::Private>, id: &[u8]| {
            let mut verify = PairVerify::default();
            let ephemeral = Ephemeral::generate().unwrap();
            let ours = ephemeral.public();
            let (m2, progress) =
                verify.handle(&encode(&[(STATE, &[1]), (PUBLIC_KEY, &ours)]), &car, DEVICE);
            assert_eq!(progress, Progress::Step(2));
            let m2 = decode(&m2).unwrap();
            let theirs = find(&m2, PUBLIC_KEY).unwrap();
            let shared = ephemeral.shared(theirs).unwrap();
            let encrypt = hkdf_sha512(
                &shared,
                "Pair-Verify-Encrypt-Salt",
                "Pair-Verify-Encrypt-Info",
            )
            .unwrap();
            let sealed = find(&m2, ENCRYPTED_DATA).unwrap();
            let inner =
                decode(&open(&encrypt, &label_nonce("PV-Msg02"), &[], sealed).unwrap()).unwrap();
            assert_eq!(find(&inner, IDENTIFIER).unwrap(), car.pairing_id.as_bytes());
            let message = [theirs, car.pairing_id.as_bytes(), &ours].concat();
            assert!(verify_ed25519(
                &car.public(),
                &message,
                find(&inner, SIGNATURE).unwrap()
            ));
            let signature = sign_ed25519(iphone_key, &[&ours[..], id, theirs].concat()).unwrap();
            let inner = encode(&[(IDENTIFIER, id), (SIGNATURE, &signature)]);
            let sealed = seal(&encrypt, &label_nonce("PV-Msg03"), &[], &inner).unwrap();
            let (m4, progress) = verify.handle(
                &encode(&[(STATE, &[3]), (ENCRYPTED_DATA, &sealed)]),
                &car,
                DEVICE,
            );
            (decode(&m4).unwrap(), progress, shared)
        };
        let stranger = PKey::generate_ed25519().unwrap();
        let (_, progress, _) = verify_with(&stranger, id);
        assert!(matches!(progress, Progress::Refused(e) if e.contains("signature")));
        assert!(
            !car.forget(DEVICE).unwrap(),
            "failed proof linked a legacy record"
        );
        let (m4, progress, shared) = verify_with(&iphone_key, id);
        assert_eq!(m4, vec![(STATE, vec![4])]);
        let Progress::Verified { iphone, keys } = progress else {
            panic!("{progress:?}");
        };
        assert_eq!(iphone, IPHONE);
        // The car reads with the iPhone's write key, and writes with its read key.
        let iphone_writes =
            hkdf_sha512(&shared, "Control-Salt", "Control-Write-Encryption-Key").unwrap();
        let iphone_reads =
            hkdf_sha512(&shared, "Control-Salt", "Control-Read-Encryption-Key").unwrap();
        assert_eq!((keys.read, keys.write), (iphone_writes, iphone_reads));

        // An iPhone the car has not paired with is refused at step 3.
        let (m4, progress, _) = verify_with(&stranger, b"STRANGER");
        assert_eq!(m4, vec![(STATE, vec![4]), (ERROR, vec![2])]);
        assert!(matches!(progress, Progress::Refused(e) if e.contains("not paired")));
        // A verified legacy record is now linked permanently.
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["devices"][IPHONE], DEVICE);
        assert!(car.forget(DEVICE).unwrap());
        let (_, progress, _) = verify_with(&iphone_key, id);
        assert!(matches!(progress, Progress::Refused(e) if e.contains("not paired")));
        assert!(LongTermKey::load_or_create(&path)
            .unwrap()
            .paired(IPHONE)
            .is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn requests_come_through_the_encrypted_channel_in_frames() {
        let (key, other) = ([1u8; 32], [2u8; 32]);
        let body = vec![0x5A; MAX_FRAME + 500];
        let mut plain = format!(
            "SETUP rtsp://fe80::1/123 RTSP/1.0\r\nCSeq: 3\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        plain.extend_from_slice(&body);
        plain.extend_from_slice(b"GET /info RTSP/1.0\r\nCSeq: 4\r\n\r\n");
        // As the iPhone seals them: two frames for the first request.
        let mut iphone = Sealer::new(key);
        let frames = iphone.seal(&plain).unwrap();
        assert_eq!(
            u16::from_le_bytes([frames[0], frames[1]]) as usize,
            MAX_FRAME
        );
        let mut reader = BufReader::new(Opener::new(&frames[..], key));
        let first = read_request(&mut reader).unwrap().unwrap();
        assert_eq!(
            (first.method.as_str(), first.body.len()),
            ("SETUP", MAX_FRAME + 500)
        );
        let second = read_request(&mut reader).unwrap().unwrap();
        assert_eq!(second.path, "/info");
        assert_eq!(read_request(&mut reader).unwrap(), None);

        // The wrong key, or a frame out of turn, does not open.
        let mut wrong = Opener::new(&frames[..], other);
        assert!(wrong.read(&mut [0u8; 16]).is_err());
        let again = Sealer::new(key).seal(b"x").unwrap();
        let joined = [&frames[..], &again[..]].concat();
        let mut late = Opener::new(&joined[..], key);
        let mut all = Vec::new();
        assert!(late.read_to_end(&mut all).is_err());

        let answer = response(
            &first,
            "200 OK",
            Some("application/octet-stream"),
            &[6, 1, 2],
        );
        let text = "RTSP/1.0 200 OK\r\nCSeq: 3\r\nServer: AirTunes/320.17\r\n\
                    Content-Type: application/octet-stream\r\nContent-Length: 3\r\n\r\n";
        assert_eq!(answer, [text.as_bytes(), &[6, 1, 2]].concat());
    }
}

/// The session once the channel is encrypted: property lists, auth-setup,
/// the session's answers, and its streams' packets.
mod session_and_streams {
    use std::cell::RefCell;
    use std::io::{self, BufReader, Read};
    use std::net::{TcpListener, TcpStream};
    use std::rc::Rc;
    use std::time::{Duration, UNIX_EPOCH};

    use super::FakeChip;
    use crate::services::carplay::bplist::{self, dict, Value};
    use crate::services::carplay::channel::{Opener, Sealer};
    use crate::services::carplay::crypto::*;
    use crate::services::carplay::mfi::{Coprocessor, REG_PROTOCOL_MAJOR};
    use crate::services::carplay::receiver::{read_request, Announcement, Request};
    use crate::services::carplay::session::*;
    use crate::services::carplay::streams::*;
    use navbridge_common::VideoCodec;

    /// A SETUP request as Python's plistlib writes it: keys shared between
    /// dictionaries, an unsigned 64-bit and a negative integer, UTF-16 text,
    /// data, a boolean and a real.
    const PLISTLIB: &str = "62706c6973743030d701020304050607081314151617185773747265616d735a74696d696e67506f7274546e616d655473656564596b656570416c69766554726174655a6465766963654e616d65a2090ed20a0b0c0d54747970655f101273747265616d436f6e6e656374696f6e4944106e140000000000000000f17d2e530d9181efd30a0b0f1011125b617564696f466f726d6174106413fffffffffffffffb11800011c7386a006900500068006f006e0065002000e9007400e94301020309233fe00000000000005f10174472697665722d732d6950686f6e652d6669667465656e08171f2a2f343e434e51565b7072838a9698a1a4a7bcc0c1ca00000000000001010000000000000019000000000000000000000000000000e4";

    fn unhex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn property_lists_read_another_writers_and_round_trip() {
        let bytes = unhex(PLISTLIB);
        let value = bplist::decode(&bytes).unwrap();
        let streams = value.get("streams").and_then(Value::array).unwrap();
        assert_eq!(streams[0].get("type"), Some(&Value::Integer(110)));
        let id = streams[0].get("streamConnectionID").unwrap();
        assert_eq!(connection_id(id), Some(17_401_115_469_474_267_631));
        let id = streams[1].get("streamConnectionID").unwrap();
        assert_eq!(
            (id, connection_id(id)),
            (&Value::Integer(-5), Some(u64::MAX - 4))
        );
        assert_eq!(
            value.get("timingPort").and_then(Value::integer),
            Some(51000)
        );
        assert_eq!(value.get("name").and_then(Value::text), Some("iPhone été"));
        assert_eq!(value.get("seed"), Some(&Value::Data(vec![1, 2, 3])));
        assert_eq!(value.get("keepAlive"), Some(&Value::Bool(true)));
        assert_eq!(value.get("rate"), Some(&Value::Real(0.5)));
        assert_eq!(
            value.get("deviceName").and_then(Value::text),
            Some("Driver-s-iPhone-fifteen")
        );
        let shown = value.to_string();
        assert!(
            shown.contains(r#""timingPort": 51000, "name": "iPhone été", "seed": <010203>"#),
            "{shown}"
        );

        // Written again, it reads the same, however many objects and long.
        assert_eq!(bplist::decode(&bplist::encode(&value)).unwrap(), value);
        let many = Value::Array(
            (0..300)
                .map(|n| Value::Integer(n * 1000))
                .chain([Value::Data(vec![7; 70000]), (-1).into()])
                .collect(),
        );
        assert_eq!(bplist::decode(&bplist::encode(&many)).unwrap(), many);

        // Cut short, or holding itself.
        assert!(bplist::decode(b"bplist00").is_err());
        assert!(bplist::decode(&bytes[..bytes.len() - 1]).is_err());
        let mut looped = b"bplist00".to_vec();
        // An array holding itself, then the offset table.
        looped.extend([0xA1, 0x00, 0x08, 0, 0, 0, 0, 0, 0, 1, 1]);
        looped.extend(1u64.to_be_bytes());
        looped.extend(0u64.to_be_bytes());
        looped.extend(10u64.to_be_bytes());
        let error = bplist::decode(&looped).unwrap_err();
        assert!(error.contains("deep"), "{error}");
    }

    /// auth-setup's answer as the iPhone reads it: the car's key, the
    /// certificate, and the signature, decrypted.
    fn read_auth_setup(answer: &[u8], iphone: &Ephemeral) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let length =
            |at: usize| u32::from_be_bytes(answer[at..at + 4].try_into().unwrap()) as usize;
        let ours = answer[..32].to_vec();
        let certificate = answer[36..36 + length(32)].to_vec();
        let at = 36 + certificate.len();
        let sealed = &answer[at + 4..];
        assert_eq!(sealed.len(), length(at));
        let shared = iphone.shared(&ours).unwrap();
        let (mut key, mut iv) = ([0u8; 16], [0u8; 16]);
        key.copy_from_slice(&sha1(&[b"AES-KEY", &shared])[..16]);
        iv.copy_from_slice(&sha1(&[b"AES-IV", &shared])[..16]);
        (ours, certificate, aes_128_ctr(&key, &iv, sealed).unwrap())
    }

    #[test]
    fn auth_setup_has_the_coprocessor_sign_both_keys() {
        let iphone = Ephemeral::generate().unwrap();
        // The fake coprocessor's signature is the digest reversed.
        let mut coprocessor = Coprocessor::new(FakeChip::new(b"CERT")).unwrap();
        let answer = auth_setup(&iphone.public(), &mut coprocessor).unwrap();
        let (ours, certificate, signature) = read_auth_setup(&answer, &iphone);
        assert_eq!(certificate, b"CERT");
        // A 3.0 coprocessor signs their SHA-256, a 2.0 one their SHA-1.
        let mut digest = sha256(&[&ours, &iphone.public()]).to_vec();
        digest.reverse();
        assert_eq!(signature, digest);
        let mut chip = FakeChip::new(b"CERT");
        chip.registers.insert(REG_PROTOCOL_MAJOR, vec![2]);
        let mut coprocessor = Coprocessor::new(chip).unwrap();
        let answer = auth_setup(&iphone.public(), &mut coprocessor).unwrap();
        let (ours, _, signature) = read_auth_setup(&answer, &iphone);
        let mut digest = sha1(&[&ours, &iphone.public()]).to_vec();
        digest.reverse();
        assert_eq!(signature, digest);
    }

    #[derive(Default)]
    struct Calls {
        events: Vec<[[u8; 32]; 2]>,
        timing: Vec<Option<u16>>,
        screens: Vec<(i128, [u8; 32])>,
        audio: Vec<(AudioStream, [u8; 32])>,
        teardowns: Vec<Option<Vec<i128>>>,
        commands: Vec<Command>,
    }

    /// Ports of its own, and what the session asked.
    struct FakeOutside(Rc<RefCell<Calls>>);

    impl Outside for FakeOutside {
        type Registers = FakeChip;

        fn coprocessor(&mut self) -> io::Result<Coprocessor<FakeChip>> {
            Coprocessor::new(FakeChip::new(b"CERT"))
        }

        fn events(&mut self, keys: [[u8; 32]; 2]) -> Result<u16, String> {
            self.0.borrow_mut().events.push(keys);
            Ok(7001)
        }

        fn timing(&mut self, iphone: Option<u16>) -> Result<u16, String> {
            self.0.borrow_mut().timing.push(iphone);
            Ok(7002)
        }

        fn screen(&mut self, kind: i128, key: [u8; 32]) -> Result<u16, String> {
            self.0.borrow_mut().screens.push((kind, key));
            Ok(7010)
        }

        fn audio(&mut self, stream: &AudioStream, key: [u8; 32]) -> Result<(u16, u16), String> {
            self.0.borrow_mut().audio.push((stream.clone(), key));
            Ok((7020, 7021))
        }

        fn teardown(&mut self, kinds: Option<Vec<i128>>) {
            self.0.borrow_mut().teardowns.push(kinds);
        }

        fn command(&mut self, command: Command) {
            self.0.borrow_mut().commands.push(command);
        }
    }

    /// POST /command with the command `kind` and its `params`.
    fn post_command(kind: &str, params: Vec<(&str, Value)>) -> Request {
        let mut entries = vec![("type", kind.into())];
        if !params.is_empty() {
            entries.push(("params", dict(params)));
        }
        request("POST", "/command", bplist::encode(&dict(entries)))
    }

    #[test]
    fn mfi4s_mutual_authentication_is_refused_by_name() {
        let calls = Rc::new(RefCell::new(Calls::default()));
        let mut session = Session::new(
            FakeOutside(calls),
            test_car(),
            Display {
                margin: 0,
                dpi: 160,
            },
            VideoCodec::H264,
            Vec::new(),
        );
        let mut asked = request("POST", "/auth-setup", vec![0; 36]);
        asked.headers.push(("X-Apple-AT".into(), "32".into()));
        let reply = session.handle(&asked);
        assert_eq!(reply.status, BAD_REQUEST);
        assert!(reply.error.is_some_and(|e| e.contains("MFi4")));
    }

    #[test]
    fn the_iphones_commands_are_passed_on() {
        let calls = Rc::new(RefCell::new(Calls::default()));
        let mut session = Session::new(
            FakeOutside(calls.clone()),
            test_car(),
            Display {
                margin: 0,
                dpi: 160,
            },
            VideoCodec::H264,
            Vec::new(),
        );
        // Answered as any other request, and passed on.
        let reply = session.handle(&post_command("requestUI", Vec::new()));
        assert_eq!(reply.status, OK);
        session.handle(&post_command("unduckAudio", Vec::new()));
        assert_eq!(
            calls.borrow().commands,
            [Command::CarScreen, Command::Duck(Duck::default())]
        );
        // Another command, or no command at all, is not.
        session.handle(&post_command("modesChanged", Vec::new()));
        session.handle(&request("POST", "/command", b"not a plist".to_vec()));
        session.handle(&request("GET", "/command", Vec::new()));
        assert_eq!(calls.borrow().commands.len(), 2);
    }

    #[test]
    fn duck_audio_gives_the_medias_level_and_its_fade() {
        let duck = |db: f32, ms: u64| {
            Some(Command::Duck(Duck {
                db,
                ramp: Duration::from_millis(ms),
            }))
        };
        // The volume in dB, as an integer or a real, and the fade's time.
        let asked = [("volume", (-20).into()), ("durationMs", 300.into())];
        assert_eq!(
            command(&post_command("duckAudio", asked.to_vec())),
            duck(-20.0, 300)
        );
        let asked = [
            ("volume", Value::Real(-6.5)),
            ("durationMs", Value::Real(1.5)),
        ];
        assert_eq!(
            command(&post_command("duckAudio", asked.to_vec())),
            duck(-6.5, 1)
        );
        // Without them: about Android Auto's ducking, at once.
        assert_eq!(
            command(&post_command("duckAudio", Vec::new())),
            duck(DUCK_DB, 0)
        );
        // Back to the full level; a fade's time within bounds.
        let asked = [("durationMs", 500.into())];
        assert_eq!(
            command(&post_command("unduckAudio", asked.to_vec())),
            duck(0.0, 500)
        );
        let asked = [("durationMs", (-5).into())];
        assert_eq!(
            command(&post_command("unduckAudio", asked.to_vec())),
            duck(0.0, 0)
        );
        let asked = [("durationMs", 3_600_000.into())];
        assert_eq!(
            command(&post_command("unduckAudio", asked.to_vec())),
            duck(0.0, 10_000)
        );
        // Levels: -20 dB a tenth, never louder than the media comes.
        let level = |db| {
            Duck {
                db,
                ..Duck::default()
            }
            .level()
        };
        assert!((level(-20.0) - 0.1).abs() < 1e-6);
        assert!((level(DUCK_DB) - 0.25).abs() < 0.01);
        assert_eq!((level(0.0), level(6.0)), (1.0, 1.0));
        assert_eq!(
            command(&post_command("requestUI", Vec::new())),
            Some(Command::CarScreen)
        );
    }

    fn request(method: &str, path: &str, body: Vec<u8>) -> Request {
        Request {
            method: method.into(),
            path: path.into(),
            protocol: "RTSP/1.0".into(),
            headers: Vec::new(),
            body,
        }
    }

    fn test_car() -> Announcement {
        Announcement {
            name: "NavBridge-984B".into(),
            interface: "wlan0".into(),
            device_id: "88:A2:9E:53:85:17".into(),
            public_key: "ab".repeat(32),
            pairing_id: "6F1E0C2A-0000-4000-8000-000000000000".into(),
            bluetooth: Some("88:A2:9E:53:85:18".into()),
        }
    }

    #[test]
    fn the_ui_size_changes_only_the_size_carplays_screen_is_said_to_have() {
        use navbridge_common::UiSize;
        let get_info = request("GET", "/info", Vec::new());
        for margin in [0, 160] {
            let mut baseline = None;
            for (dpi, expected) in [
                // 2.655 points a millimetre: 457 and 400 points wide.
                (UiSize::Small.dpi(), [172, 103]),
                (UiSize::Normal.dpi(), [151, 91]),
                // core.toml's own, within what an iPhone takes.
                (180, [134, 80]),
                (120, [201, 121]),
                (1, [400, 240]),
                (1000, [100, 60]),
                // Not known: Normal's.
                (0, [151, 91]),
            ] {
                let mut session = Session::new(
                    FakeOutside(Rc::default()),
                    test_car(),
                    Display { margin, dpi },
                    VideoCodec::H265,
                    vec![9; 32],
                );
                let reply = session.handle(&get_info);
                let info = bplist::decode(&reply.body.bytes()).unwrap();
                let display = &info.get("displays").and_then(Value::array).unwrap()[0];
                let number = |key| display.get(key).and_then(Value::integer).unwrap();
                assert_eq!(
                    [number("widthPhysical"), number("heightPhysical")],
                    expected
                );
                assert_eq!([number("widthPixels"), number("heightPixels")], [800, 480]);
                // iOS stretches the picture when the shapes differ by 1%.
                let shape = expected[0] as f64 * 480.0 / (expected[1] as f64 * 800.0);
                assert!((0.99..=1.01).contains(&shape), "{dpi}: {shape}");
                assert_eq!(display.get("viewAreas").is_some(), margin > 0);
                assert_eq!(info.get("hevcInfo"), Some(&dict([])));
                let geometry = (
                    display.get("viewAreas").cloned(),
                    info.get("hidDevices").unwrap().clone(),
                );
                assert_eq!(&geometry, baseline.get_or_insert_with(|| geometry.clone()));
            }
        }
    }

    #[test]
    fn hevc_requires_both_the_car_and_the_iphone() {
        let get_info = request("GET", "/info", Vec::new());
        let modern = dict([(
            "features",
            vec!["hevc".into(), "viewAreas".into(), "other".into()].into(),
        )]);
        let legacy = dict([("features", vec!["viewAreas".into()].into())]);
        for (codec, margin, proposal, enabled) in [
            (VideoCodec::H264, 0, &modern, None),
            (VideoCodec::H265, 0, &dict([]), None),
            (
                VideoCodec::H265,
                0,
                &dict([("features", "hevc".into())]),
                None,
            ),
            (VideoCodec::H265, 160, &legacy, None),
            (VideoCodec::H265, 0, &modern, Some(vec!["hevc".into()])),
            (
                VideoCodec::H265,
                160,
                &modern,
                Some(vec!["hevc".into(), "viewAreas".into()]),
            ),
        ] {
            let mut session = Session::new(
                FakeOutside(Rc::default()),
                test_car(),
                Display { margin, dpi: 160 },
                codec,
                vec![9; 32],
            );
            let initial = bplist::decode(&session.handle(&get_info).body.bytes()).unwrap();
            assert_eq!(
                initial.get("hevcInfo"),
                (codec == VideoCodec::H265).then(|| dict([])).as_ref()
            );
            let setup = request("SETUP", "rtsp://fe80::1/4242", bplist::encode(proposal));
            let reply = session.handle(&setup);
            assert_eq!(reply.status, OK);
            let answer = bplist::decode(&reply.body.bytes()).unwrap();
            let accepted = enabled.is_some();
            assert_eq!(
                answer.get("enabledFeatures"),
                enabled.map(Value::Array).as_ref()
            );
            let after = bplist::decode(&session.handle(&get_info).body.bytes()).unwrap();
            assert_eq!(after.get("hevcInfo").is_some(), accepted);
            assert_eq!(after.get("displays"), initial.get("displays"));
        }
    }

    #[test]
    fn the_session_answers_auth_setup_info_and_setup() {
        let car = test_car();
        let calls = Rc::new(RefCell::new(Calls::default()));
        let shared = vec![9u8; 32];
        let mut session = Session::new(
            FakeOutside(calls.clone()),
            car,
            Display {
                margin: 0,
                dpi: 160,
            },
            VideoCodec::H264,
            shared.clone(),
        );
        let setup = |body: &Value| request("SETUP", "rtsp://fe80::1/4242", bplist::encode(body));

        // GET /info: the car, its screen and its input devices.
        let reply = session.handle(&request("GET", "/info", Vec::new()));
        assert_eq!(
            (reply.status, reply.body.content_type()),
            (OK, Some(PLIST_TYPE))
        );
        let info = bplist::decode(&reply.body.bytes()).unwrap();
        assert_eq!(
            info.get("deviceID").and_then(Value::text),
            Some("88:A2:9E:53:85:17")
        );
        assert_eq!(
            info.get("features").and_then(Value::integer),
            Some(0x61_4454_0380)
        );
        assert_eq!(
            info.get("bluetoothIDs"),
            Some(&vec!["88:A2:9E:53:85:18".into()].into())
        );
        let display = &info.get("displays").and_then(Value::array).unwrap()[0];
        let size =
            ["widthPixels", "heightPixels"].map(|key| display.get(key).and_then(Value::integer));
        assert_eq!(size, [Some(800), Some(480)]);
        // The panel's shape: the iPhone draws on the whole screen.
        assert_eq!(display.get("viewAreas"), None);
        let devices = info.get("hidDevices").and_then(Value::array).unwrap();
        let Some(Value::Data(touch)) = devices[0].get("hidDescriptor") else {
            panic!("{info}");
        };
        // Two fingers, each up to 800 by 480.
        assert_eq!(touch.len(), 6 + 2 * 51 + 1);
        assert_eq!(&touch[38..41], [0x26, 0x20, 0x03]);
        assert_eq!(&touch[49..52], [0x26, 0xE0, 0x01]);
        assert_eq!(
            devices[1].get("uuid").and_then(Value::text),
            Some("4e420002")
        );
        assert_eq!(devices[1].get("displayUUID"), display.get("uuid"));
        assert_eq!(
            devices[2].get("uuid").and_then(Value::text),
            Some("4e420003")
        );
        assert_eq!(
            devices[3].get("uuid").and_then(Value::text),
            Some("4e420004")
        );

        // The audio it takes, as LIVI's: Opus both ways for calls and Siri,
        // AAC-LC for buffered media, and a latency for each kind.
        let formats = info.get("audioFormats").and_then(Value::array).unwrap();
        let format = |kind: i128, audio_type: &str, key: &str| {
            formats
                .iter()
                .find(|f| {
                    f.get("type").and_then(Value::integer) == Some(kind)
                        && f.get("audioType").and_then(Value::text) == Some(audio_type)
                })
                .and_then(|f| f.get(key))
                .and_then(Value::integer)
        };
        assert_eq!(formats.len(), 9);
        for audio_type in ["telephony", "speechRecognition"] {
            for key in ["audioOutputFormats", "audioInputFormats"] {
                assert_eq!(format(100, audio_type, key), Some(0x7000_4154));
            }
        }
        assert_eq!(
            format(100, "default", "audioOutputFormats"),
            Some(0x7000_C3FC)
        );
        assert_eq!(
            format(101, "default", "audioOutputFormats"),
            Some(0x7000_C3FC)
        );
        assert_eq!(format(100, "media", "audioOutputFormats"), Some(0x8000));
        assert_eq!(format(102, "media", "audioOutputFormats"), Some(0x80_0000));
        assert_eq!(format(102, "media", "audioInputFormats"), None);
        let latencies = info.get("audioLatencies").and_then(Value::array).unwrap();
        assert_eq!(latencies.len(), 9);

        // auth-setup: the coprocessor's answer; a body of another shape is refused.
        let iphone = Ephemeral::generate().unwrap();
        let body = [&[AUTH_VERSION][..], &iphone.public()].concat();
        let reply = session.handle(&request("POST", "/auth-setup", body));
        let Body::Octets(answer) = &reply.body else {
            panic!("{reply:?}");
        };
        assert_eq!(read_auth_setup(answer, &iphone).1, b"CERT");
        let refused = session.handle(&request("POST", "/auth-setup", vec![2; 33]));
        assert_eq!(refused.status, BAD_REQUEST);

        // SETUP without streams: the event channel's and timing's ports.
        let reply = session.handle(&setup(&dict([
            ("timingPort", 51000.into()),
            ("timingProtocol", "NTP".into()),
        ])));
        assert_eq!(
            reply.body,
            Body::Plist(dict([
                ("eventPort", 7001.into()),
                ("timingPort", 7002.into())
            ]))
        );
        let events = ["Events-Read-Encryption-Key", "Events-Write-Encryption-Key"]
            .map(|info| hkdf_sha512(&shared, "Events-Salt", info).unwrap());
        assert_eq!(calls.borrow().events, [events]);
        assert_eq!(calls.borrow().timing, [Some(51000)]);

        // SETUP with streams: the screen's and the audio's ports, each with
        // a key of its own; a stream the car does not take is left out.
        let reply = session.handle(&setup(&dict([(
            "streams",
            vec![
                dict([
                    ("type", 110.into()),
                    (
                        "streamConnectionID",
                        Value::Integer(17_401_115_469_474_267_631),
                    ),
                ]),
                dict([
                    ("type", 100.into()),
                    ("streamConnectionID", (-5).into()),
                    ("audioFormat", 0x8000.into()),
                    ("audioType", "telephony".into()),
                    ("input", true.into()),
                    ("dataPort", 61_000.into()),
                ]),
                dict([("type", 130.into()), ("seed", 7.into())]),
            ]
            .into(),
        )])));
        let streams = vec![
            dict([("type", 110.into()), ("dataPort", 7010.into())]),
            dict([
                ("type", 100.into()),
                ("dataPort", 7020.into()),
                ("controlPort", 7021.into()),
                ("streamConnectionID", (-5).into()),
            ]),
        ];
        assert_eq!(reply.body, Body::Plist(dict([("streams", streams.into())])));
        let sealed = |id: u64, info: &str| {
            hkdf_sha512(&shared, &format!("DataStream-Salt{id}"), info).unwrap()
        };
        let key = |id: u64| sealed(id, "DataStream-Output-Encryption-Key");
        assert_eq!(
            calls.borrow().screens,
            [(110, key(17_401_115_469_474_267_631))]
        );
        let telephony = AudioStream {
            kind: 100,
            audio_type: "telephony".into(),
            format: 0x8000,
            microphone: Some(Microphone {
                port: 61_000,
                key: sealed(u64::MAX - 4, "DataStream-Input-Encryption-Key"),
            }),
        };
        assert_eq!(calls.borrow().audio, [(telephony, key(u64::MAX - 4))]);

        // A SETUP that is no property list; RECORD and the rest; TEARDOWN.
        let refused = session.handle(&request("SETUP", "rtsp://fe80::1/4242", b"{}".to_vec()));
        assert_eq!(refused.status, BAD_REQUEST);
        let reply = session.handle(&request("RECORD", "rtsp://fe80::1/4242", Vec::new()));
        assert_eq!((reply.status, reply.body), (OK, Body::Empty));
        assert_eq!(
            session
                .handle(&request("POST", "/feedback", Vec::new()))
                .status,
            OK
        );
        let teardown = dict([("streams", vec![dict([("type", 110.into())])].into())]);
        let mut teardown = setup(&teardown);
        teardown.method = "TEARDOWN".into();
        session.handle(&teardown);
        session.handle(&request("TEARDOWN", "rtsp://fe80::1/4242", Vec::new()));
        assert_eq!(calls.borrow().teardowns, [Some(vec![110]), None]);
    }

    #[test]
    fn timing_answers_requests_and_measures_the_iphones_clock() {
        // NTP counts from 1900, with a 32-bit fraction.
        let half_past = UNIX_EPOCH + Duration::from_millis(1500);
        assert_eq!(ntp(half_past), 2_208_988_801 << 32 | 0x8000_0000);
        let request = timing_request(0x1111);
        assert_eq!(request[..4], [0x80, TIMING_REQUEST, 0, 7]);
        assert_eq!(request[24..], 0x1111u64.to_be_bytes());
        // The iPhone's request answered: its time echoed, then when it came
        // and when it went.
        let answer = timing_answer(&request, 0x2222, 0x3333).unwrap();
        assert_eq!(answer[..4], [0x80, TIMING_ANSWER, 0, 7]);
        assert_eq!(answer[8..16], 0x1111u64.to_be_bytes());
        assert_eq!(answer[16..24], 0x2222u64.to_be_bytes());
        assert_eq!(answer[24..], 0x3333u64.to_be_bytes());
        assert_eq!(timing_answer(&answer, 1, 2), None);
        assert_eq!(timing_answer(&request[..31], 1, 2), None);

        // The car's request, answered by a clock 2 s ahead, 0.25 s each way,
        // in 0.5 s.
        let second = 1u64 << 32;
        let t1 = 100 * second;
        let answer = timing_answer(
            &timing_request(t1),
            t1 + 2 * second + second / 4,
            t1 + 2 * second + 3 * second / 4,
        )
        .unwrap();
        assert_eq!(timing_measure(&answer, t1, t1 + second), Some((2.0, 0.5)));
        // Not the answer to that request.
        assert_eq!(timing_measure(&answer, t1 + 1, t1 + second), None);
    }

    fn screen_message(opcode: u8, body: &[u8]) -> ([u8; SCREEN_HEADER], Vec<u8>) {
        let mut header = [0u8; SCREEN_HEADER];
        header[..4].copy_from_slice(&(body.len() as u32).to_le_bytes());
        header[4] = opcode;
        // The rest of the header is the frame's own, as its time.
        header[8..16].copy_from_slice(&42u64.to_le_bytes());
        (header, body.to_vec())
    }

    /// Frame `number` as the iPhone seals it: its header is the associated
    /// data.
    fn sealed_frame(key: &[u8; 32], number: u64, frame: &[u8]) -> ([u8; SCREEN_HEADER], Vec<u8>) {
        let (header, _) = screen_message(SCREEN_FRAME, &vec![0; frame.len() + TAG]);
        let body = seal(key, &counter_nonce(number), &header, frame).unwrap();
        (header, body)
    }

    #[test]
    fn the_screen_streams_frames_open_in_turn() {
        let key = [5u8; 32];
        let mut screen = ScreenStream::new(key);
        // The codec's configuration, plain.
        let avcc = IPHONE_AVCC.to_vec();
        let (header, body) = screen_message(SCREEN_CONFIG, &avcc);
        assert_eq!(screen.open(&header, body), Screen::Config(avcc.clone()));
        // A frame in AVCC's form: an IDR slice after its length.
        let frame = [&[0, 0, 0, 3][..], &[0x65, 0x88, 0x84]].concat();
        let (header, body) = sealed_frame(&key, 0, &frame);
        assert_eq!(screen.open(&header, body), Screen::Frame(frame.clone()));
        // Out of turn, or with its header changed, a frame is dropped; the
        // next still opens.
        let (header, body) = sealed_frame(&key, 5, &frame);
        assert_eq!(screen.open(&header, body), Screen::Refused);
        let (mut header, body) = sealed_frame(&key, 1, &frame);
        header[100] ^= 1;
        assert_eq!(screen.open(&header, body.clone()), Screen::Refused);
        header[100] ^= 1;
        assert_eq!(screen.open(&header, body), Screen::Frame(frame.clone()));
        // Too short to be sealed: plain. Another opcode.
        let (header, body) = screen_message(SCREEN_FRAME, &[1, 2, 3]);
        assert_eq!(screen.open(&header, body), Screen::Frame(vec![1, 2, 3]));
        let (header, body) = screen_message(9, &[]);
        assert_eq!(screen.open(&header, body), Screen::Other(9));

        assert_eq!(nal_types(&frame, false), Some(vec![5]));
        assert_eq!(nal_types(&[0, 0, 0, 2, 0x26, 0x01], true), Some(vec![19]));
        // Annex B's start code is no length.
        assert_eq!(nal_types(&[0, 0, 0, 1, 0x65, 0x88], false), None);

        // Messages one after another, as the stream carries them, until it
        // closes between two.
        let mut bytes = Vec::new();
        for (header, body) in [
            screen_message(SCREEN_CONFIG, &avcc),
            sealed_frame(&key, 0, &frame),
        ] {
            bytes.extend(header);
            bytes.extend(body);
        }
        let mut reader = &bytes[..];
        let (header, body) = read_screen_message(&mut reader).unwrap().unwrap();
        assert_eq!((header[4], body), (SCREEN_CONFIG, avcc));
        let (header, _) = read_screen_message(&mut reader).unwrap().unwrap();
        assert_eq!(header[4], SCREEN_FRAME);
        assert!(read_screen_message(&mut reader).unwrap().is_none());
        let mut huge = [0u8; SCREEN_HEADER];
        huge[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(read_screen_message(&mut &huge[..]).is_err());
    }

    #[test]
    fn the_event_channel_opens_with_whichever_key_the_iphone_seals_with() {
        let keys = [[1u8; 32], [2u8; 32]];
        let frames = Sealer::new(keys[1])
            .seal(b"POST /command RTSP/1.0\r\nCSeq: 1\r\n\r\n")
            .unwrap();
        let mut reader = BufReader::new(Opener::either(&frames[..], &keys));
        let request = read_request(&mut reader).unwrap().unwrap();
        assert_eq!(
            (request.method.as_str(), reader.get_ref().chosen()),
            ("POST", Some(1))
        );
        let mut neither = Opener::either(&frames[..], &[[3u8; 32]]);
        assert!(neither.read(&mut [0u8; 8]).is_err());
    }

    #[test]
    fn the_car_asks_the_iphone_on_the_event_channel() {
        let key = [7u8; 32];
        let channel = EventChannel::default();
        // Not yet open: nothing is sent.
        assert_eq!(channel.command(&force_keyframe(SCREEN_UUID)), Ok(false));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let iphone = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        channel.open(listener.accept().unwrap().0, key);
        assert_eq!(channel.command(&force_keyframe(SCREEN_UUID)), Ok(true));
        assert_eq!(channel.command(&force_keyframe("another")), Ok(true));
        let mut reader = BufReader::new(Opener::new(iphone, key));
        for (sequence, uuid) in [("1", SCREEN_UUID), ("2", "another")] {
            let request = read_request(&mut reader).unwrap().unwrap();
            assert_eq!(
                (
                    request.method.as_str(),
                    request.path.as_str(),
                    request.header("CSeq")
                ),
                ("POST", "/command", Some(sequence))
            );
            assert_eq!(request.header("Content-Type"), Some(PLIST_TYPE));
            let command = bplist::decode(&request.body).unwrap();
            assert_eq!(
                command.get("type").and_then(Value::text),
                Some("forceKeyFrame")
            );
            let params = command.get("params").unwrap();
            assert_eq!(params.get("uuid").and_then(Value::text), Some(uuid));
        }
        channel.close();
        assert_eq!(channel.command(&force_keyframe(SCREEN_UUID)), Ok(false));

        // The iPhone's answers to them, whatever their reason.
        for (line, status, reason) in [
            ("RTSP/1.0 200 OK", "200", "OK"),
            ("RTSP/1.0 400 Bad Request", "400", "Bad Request"),
        ] {
            let text = format!("{line}\r\nCSeq: 1\r\n\r\n");
            let answer = read_request(&mut text.as_bytes()).unwrap().unwrap();
            assert!(answer.is_answer());
            assert_eq!(
                (answer.path.as_str(), answer.protocol.as_str()),
                (status, reason)
            );
        }
        let request = read_request(&mut &b"POST /command RTSP/1.0\r\n\r\n"[..])
            .unwrap()
            .unwrap();
        assert!(!request.is_answer());
        assert!(read_request(&mut &b"POST /command RTSP/1.0 more\r\n\r\n"[..]).is_err());
    }

    /// The iPhone's screen configuration, as it sent it: avcC's record for
    /// H.264's High profile at level 3.1, 800x480.
    const IPHONE_AVCC: [u8; 39] = [
        0x01, 0x64, 0x00, 0x1F, 0xFF, 0xE1, 0x00, 0x14, 0x27, 0x64, 0x00, 0x1F, 0xAC, 0x13, 0x14,
        0x50, 0x32, 0x0F, 0x69, 0xB8, 0x08, 0x08, 0x30, 0x36, 0x82, 0x21, 0x19, 0x60, 0x01, 0x00,
        0x04, 0x28, 0xEE, 0x3C, 0xB0, 0x02, 0x00, 0x00, 0x00,
    ];

    /// An iPhone Air's, on iOS 27.2.1, as it sent it: H.265's Main profile at
    /// level 3.1, 800x480, in hvc1's sample entry, with hvcC's box and then
    /// the colours'.
    const IPHONE_HVC1: &str = "\
        000000f768766331000000000000ffff00000000000000000000020000000200032001e00048\
        0000004800000000000000010448455643000000000000000000000000000000000000000000\
        0000000000000018ffff0000008b68766343010160000000b000000000005df000fcfdf8f800\
        000b03a00001001840010c01ffff016000000300b0000003000003005d0cc090a10001003e42\
        0101016000000300b0000003000003005da0064201e1620339245218b9fc4fc2fe86fd43fea8\
        23f5504feaa82bf55505feaaa833f555529b8086808040a2000100074401c0724c16c9000000\
        12636f6c726e636c630001000d000100000000";

    #[test]
    fn a_sample_entrys_configuration_is_read() {
        let entry: Vec<u8> = (0..IPHONE_HVC1.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&IPHONE_HVC1[at..at + 2], 16).unwrap())
            .collect();
        let annex = AnnexB::configure(&entry).unwrap();
        assert_eq!(annex.codec, VideoCodec::H265);
        // Its VPS, SPS and PPS, as they stand in it.
        let (vps, sps, pps) = (&entry[122..146], &entry[151..213], &entry[218..225]);
        let start = [0, 0, 0, 1];
        assert_eq!(
            annex.parameter_sets,
            [&start[..], vps, &start, sps, &start, pps].concat()
        );
        assert_eq!((vps[0], sps[0], pps[0]), (0x40, 0x42, 0x44));
        // Its first frame, of NAL type 20, is a keyframe.
        let (_, keyframe) = annex.access_unit(&[0, 0, 0, 2, 0x28, 0x01]).unwrap();
        assert!(keyframe);

        // Its boxes in another order, and H.264's.
        let (head, hvcc, colours) = (&entry[..86], &entry[86..225], &entry[225..243]);
        let swapped = [head, colours, hvcc].concat();
        assert_eq!(
            AnnexB::configure(&swapped).unwrap().parameter_sets,
            annex.parameter_sets
        );
        let mut avc1 = head.to_vec();
        avc1[4..8].copy_from_slice(b"avc1");
        avc1.extend([0, 0, 0, 47]);
        avc1.extend(b"avcC");
        avc1.extend(IPHONE_AVCC);
        assert_eq!(
            AnnexB::configure(&avc1).unwrap().parameter_sets,
            AnnexB::configure(&IPHONE_AVCC).unwrap().parameter_sets
        );

        // Cut short anywhere before the configuration's end, without one, or
        // with a box whose size does not hold.
        for length in 0..225 {
            assert!(AnnexB::configure(&entry[..length]).is_none(), "{length}");
        }
        assert!(AnnexB::configure(&[head, colours, &[0; 4]].concat()).is_none());
        for size in [0, 7, u32::MAX] {
            let mut broken = entry.clone();
            broken[86..90].copy_from_slice(&size.to_be_bytes());
            assert!(AnnexB::configure(&broken).is_none(), "{size}");
        }
    }

    #[test]
    fn the_screens_video_becomes_annex_b() {
        let sps = &IPHONE_AVCC[8..28];
        let pps = &IPHONE_AVCC[31..35];
        let start = [0, 0, 0, 1];
        let parameter_sets = [&start[..], sps, &start, pps].concat();
        // As the iPhone sends it, and in an MP4 box.
        let boxed = [&[0, 0, 0, 47][..], b"avcC", &IPHONE_AVCC].concat();
        for config in [&IPHONE_AVCC[..], &boxed] {
            let annex = AnnexB::configure(config).unwrap();
            assert_eq!(annex.codec, VideoCodec::H264);
            assert_eq!(annex.parameter_sets, parameter_sets);
        }
        let annex = AnnexB::configure(&IPHONE_AVCC).unwrap();
        // A keyframe comes after the parameter sets; other frames alone.
        let idr = [0, 0, 0, 3, 0x65, 0x88, 0x84];
        assert_eq!(
            annex.access_unit(&idr),
            Some((
                [&parameter_sets[..], &start, &[0x65, 0x88, 0x84]].concat(),
                true
            ))
        );
        let two = [0, 0, 0, 2, 0x06, 0x05, 0, 0, 0, 2, 0x41, 0x9A];
        assert_eq!(
            annex.access_unit(&two),
            Some((vec![0, 0, 0, 1, 0x06, 0x05, 0, 0, 0, 1, 0x41, 0x9A], false))
        );
        // Lengths that do not hold.
        assert_eq!(annex.access_unit(&[0, 0, 0, 9, 0x41]), None);
        assert_eq!(annex.access_unit(&[0, 0, 1]), None);

        // hvcC's record: its VPS, SPS and PPS, and an H.265 keyframe.
        let mut hvcc = vec![0x01];
        hvcc.extend([0u8; 20]);
        hvcc.extend([0xF3, 3]);
        for (kind, unit) in [
            (0x20, [0x40, 0x01]),
            (0x21, [0x42, 0x01]),
            (0x22, [0x44, 0x01]),
        ] {
            hvcc.extend([kind, 0, 1, 0, 2]);
            hvcc.extend(unit);
        }
        let annex = AnnexB::configure(&hvcc).unwrap();
        assert_eq!(annex.codec, VideoCodec::H265);
        assert_eq!(
            annex.parameter_sets,
            [0, 0, 0, 1, 0x40, 1, 0, 0, 0, 1, 0x42, 1, 0, 0, 0, 1, 0x44, 1]
        );
        let (unit, keyframe) = annex.access_unit(&[0, 0, 0, 2, 0x26, 0x01]).unwrap();
        assert!(keyframe && unit.ends_with(&[0, 0, 0, 1, 0x26, 0x01]));
        assert!(!annex.access_unit(&[0, 0, 0, 2, 0x02, 0x01]).unwrap().1);

        // Neither.
        assert!(AnnexB::configure(&[0x02, 0x64, 0x00]).is_none());
        assert!(AnnexB::configure(&[]).is_none());
    }
}

mod input_and_connections {
    use std::io::Read;
    use std::net::{TcpListener, TcpStream};

    use crate::services::android_auto::LentInput;
    use crate::services::carplay::bplist::{self, Value};
    use crate::services::carplay::input::*;
    use crate::services::carplay::receiver::Connections;
    use crate::services::carplay::session::{
        KNOB_DESCRIPTOR, KNOB_UID, MEDIA_UID, TELEPHONY_DESCRIPTOR, TELEPHONY_UID, TOUCH_UID,
    };
    use navbridge_common::{NavigationKey, PhoneAction, TouchKind, VideoCodec};

    #[test]
    fn the_cars_keys_turn_and_press_the_knob() {
        let knob = |report: [u8; 4]| (KNOB_UID, report.to_vec());
        let rest = knob([0; 4]);
        for (key, report) in [
            (NavigationKey::Select, [KNOB_SELECT, 0, 0, 0]),
            (NavigationKey::Back, [KNOB_BACK, 0, 0, 0]),
            (NavigationKey::Left, [0, 0, 0, 0xFF]),
            (NavigationKey::Right, [0, 0, 0, 1]),
            (NavigationKey::Up, [0, 0, 0x81, 0]),
            (NavigationKey::Down, [0, 0, 0x7F, 0]),
        ] {
            // Tapped on press, the knob then at rest; nothing on release.
            assert_eq!(
                reports(LentInput::Key(key, true), 0),
                [knob(report), rest.clone()]
            );
            assert!(reports(LentInput::Key(key, false), 0).is_empty());
        }
        assert_eq!(
            reports(LentInput::Phone(PhoneAction::PhoneHome), 0),
            [knob([KNOB_HOME, 0, 0, 0]), rest]
        );
        assert_eq!(knob_report(0, -127, 127, -1), [0, 0x81, 0x7F, 0xFF]);
        // From the lowest bit: button 1, AC Home and AC Back, as an iPhone
        // reads them; buttons 2 and 3 it took for select.
        let at = |usage: &[u8]| {
            KNOB_DESCRIPTOR
                .windows(usage.len())
                .position(|w| w == usage)
        };
        let select = at(&[0x09, 0x01]).unwrap();
        let home = at(&[0x0A, 0x23, 0x02]).unwrap();
        let back = at(&[0x0A, 0x24, 0x02]).unwrap();
        assert!(select < home && home < back);
        assert_eq!((KNOB_SELECT, KNOB_HOME, KNOB_BACK), (1, 2, 4));
        // X and Y a pointer's, from -127 to 127: from -1 to 1, an iPhone
        // moved the focus for a turn only at the next report.
        let pointer = at(&[
            0x09, 0x01, 0xA1, 0x00, 0x09, 0x30, 0x09, 0x31, 0x15, 0x81, 0x25, 0x7F,
        ]);
        assert!(back < pointer.unwrap());
        // The media keys: the key, then none.
        for (action, key) in [
            (PhoneAction::PlayPause, MEDIA_PLAY_PAUSE),
            (PhoneAction::NextTrack, MEDIA_NEXT),
            (PhoneAction::PreviousTrack, MEDIA_PREVIOUS),
        ] {
            assert_eq!(
                reports(LentInput::Phone(action), 0),
                [(MEDIA_UID, vec![key]), (MEDIA_UID, vec![0])]
            );
            assert!(commands(LentInput::Phone(action)).is_empty());
        }
    }

    #[test]
    fn the_phones_actions_are_requests_of_their_own() {
        let siri = commands(LentInput::Phone(PhoneAction::VoiceAssistant));
        let actions: Vec<_> = siri
            .iter()
            .map(|command| {
                assert_eq!(
                    command.get("type").and_then(Value::text),
                    Some("requestSiri")
                );
                command
                    .get("params")
                    .and_then(|params| params.get("siriAction"))
                    .and_then(Value::integer)
            })
            .collect();
        assert_eq!(actions, [Some(2), Some(3)]);
        for (action, url) in [
            (PhoneAction::OpenMaps, MAPS_URL),
            (PhoneAction::OpenMedia, MEDIA_URL),
        ] {
            let [command] = &commands(LentInput::Phone(action))[..] else {
                panic!("one request for {action:?}");
            };
            assert_eq!(command.get("type").and_then(Value::text), Some("requestUI"));
            let params = command.get("params").unwrap();
            assert_eq!(params.get("url").and_then(Value::text), Some(url));
            assert!(reports(LentInput::Phone(action), 0).is_empty());
        }
        assert!(commands(LentInput::Phone(PhoneAction::AnswerCall)).is_empty());
        assert!(commands(LentInput::Key(NavigationKey::Select, true)).is_empty());
    }

    #[test]
    fn calls_are_answered_and_ended_with_the_telephony_keys() {
        for (action, key) in [
            (PhoneAction::AnswerCall, TELEPHONY_HOOK_SWITCH),
            (PhoneAction::EndCall, TELEPHONY_DROP),
        ] {
            assert_eq!(
                reports(LentInput::Phone(action), 0),
                [(TELEPHONY_UID, vec![key]), (TELEPHONY_UID, vec![0])]
            );
        }
        // Hook switch and drop, at their places in the descriptor's list.
        let descriptor = TELEPHONY_DESCRIPTOR;
        let usages: Vec<u8> = descriptor
            .windows(2)
            .filter(|pair| pair[0] == 0x09)
            .map(|pair| pair[1])
            .skip(1)
            .collect();
        assert_eq!(usages[usize::from(TELEPHONY_HOOK_SWITCH)], 0x20);
        assert_eq!(usages[usize::from(TELEPHONY_DROP)], 0x26);
    }

    #[test]
    fn the_cars_state_goes_as_night_mode_and_limited_ui() {
        let sent = |input| {
            assert!(reports(input, 0).is_empty());
            let [command] = &commands(input)[..] else {
                panic!("one command for {input:?}");
            };
            command.clone()
        };
        for night in [true, false] {
            assert_eq!(
                sent(LentInput::Night(night)),
                bplist::dict([
                    ("type", "setNightMode".into()),
                    ("params", bplist::dict([("nightMode", night.into())])),
                ])
            );
        }
        for limited in [true, false] {
            assert_eq!(
                sent(LentInput::Restricted(limited)),
                bplist::dict([
                    ("type", "setLimitedUI".into()),
                    ("params", bplist::dict([("limitedUI", limited.into())])),
                ])
            );
        }
    }

    #[test]
    fn on_a_4_3_panel_the_iphone_draws_between_margins() {
        use crate::services::carplay::receiver::Announcement;
        use crate::services::carplay::session::{info, Display};

        let car = Announcement {
            name: "NavBridge-984B".into(),
            interface: "wlan0".into(),
            device_id: "88:A2:9E:53:85:17".into(),
            public_key: "ab".repeat(32),
            pairing_id: "6F1E0C2A-0000-4000-8000-000000000000".into(),
            bluetooth: None,
        };
        // As Android Auto's: the 800x480 screen, of which the iPhone draws
        // in the middle 640x480, 80 columns from each side.
        let info = bplist::decode(&bplist::encode(&info(
            &car,
            Display {
                margin: 160,
                dpi: 140,
            },
            VideoCodec::H264,
        )))
        .unwrap();
        let display = &info.get("displays").and_then(Value::array).unwrap()[0];
        let number = |value: &Value, key: &str| value.get(key).and_then(Value::integer);
        assert_eq!(
            [
                number(display, "widthPixels"),
                number(display, "heightPixels")
            ],
            [Some(800), Some(480)]
        );
        let areas = display.get("viewAreas").and_then(Value::array).unwrap();
        assert_eq!(areas.len(), 1);
        assert_eq!(
            [
                "widthPixels",
                "heightPixels",
                "originXPixels",
                "originYPixels"
            ]
            .map(|key| number(&areas[0], key)),
            [Some(640), Some(480), Some(80), Some(0)]
        );
        assert_eq!(number(display, "initialViewArea"), Some(0));

        // A touch on the UI's left edge lands on the view area's; one past
        // its right edge, on the view area's last column.
        let x = |touch: Vec<(u32, Vec<u8>)>| u16::from_le_bytes([touch[0].1[2], touch[0].1[3]]);
        assert_eq!(
            x(reports(LentInput::Touch(TouchKind::Down, 0, 10), 160)),
            80
        );
        assert_eq!(
            x(reports(LentInput::Touch(TouchKind::Move, 320, 10), 160)),
            400
        );
        assert_eq!(
            x(reports(LentInput::Touch(TouchKind::Up, 5000, 10), 160)),
            719
        );
    }

    #[test]
    fn the_cars_tile_has_its_icons() {
        use crate::services::carplay::receiver::Announcement;
        use crate::services::carplay::session::{info, Display, CAR_ICONS, CAR_ICON_LABEL};

        let car = Announcement {
            name: "NavBridge-984B".into(),
            interface: "wlan0".into(),
            device_id: "88:A2:9E:53:85:17".into(),
            public_key: "ab".repeat(32),
            pairing_id: "6F1E0C2A-0000-4000-8000-000000000000".into(),
            bluetooth: None,
        };
        let info = bplist::decode(&bplist::encode(&info(
            &car,
            Display {
                margin: 0,
                dpi: 160,
            },
            VideoCodec::H264,
        )))
        .unwrap();
        assert_eq!(info.get("oemIconVisible"), Some(&Value::Bool(true)));
        assert_eq!(
            info.get("oemIconLabel").and_then(Value::text),
            Some(CAR_ICON_LABEL)
        );
        let icons = info.get("oemIcons").and_then(Value::array).unwrap();
        assert_eq!(icons.len(), CAR_ICONS.len());
        for (icon, &(size, png)) in icons.iter().zip(&CAR_ICONS) {
            // Each a square PNG of the size it is said to be (its IHDR).
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
            let side = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
            assert_eq!((side(16), side(20)), (size, size));
            let number = |key| icon.get(key).and_then(Value::integer);
            assert_eq!(
                (number("widthPixels"), number("heightPixels")),
                (Some(size.into()), Some(size.into()))
            );
            assert_eq!(icon.get("imageData"), Some(&Value::Data(png.to_vec())));
            assert_eq!(icon.get("prerendered"), Some(&Value::Bool(true)));
        }
    }

    #[test]
    fn touches_are_the_touch_screens_reports() {
        // Six bytes a finger: its index, touching, X and Y little-endian.
        let down = reports(LentInput::Touch(TouchKind::Down, 0x123, 0x45), 0);
        assert_eq!(
            down,
            [(TOUCH_UID, vec![0, 1, 0x23, 0x01, 0x45, 0, 1, 0, 0, 0, 0, 0])]
        );
        let moved = reports(LentInput::Touch(TouchKind::Move, 10, 20), 0);
        assert_eq!(moved[0].1[..6], [0, 1, 10, 0, 20, 0]);
        let up = reports(LentInput::Touch(TouchKind::Up, 10, 20), 0);
        assert_eq!(up[0].1[..6], [0, 0, 10, 0, 20, 0]);
        // Within the screen's 800x480 pixels.
        assert_eq!(
            touch_report(true, 5000, 5000)[2..6],
            [0x1F, 0x03, 0xDF, 0x01]
        );

        let command =
            bplist::decode(&bplist::encode(&hid_send_report(KNOB_UID, &[1, 0, 0, 0]))).unwrap();
        assert_eq!(
            command.get("type").and_then(Value::text),
            Some("hidSendReport")
        );
        assert_eq!(command.get("uuid").and_then(Value::text), Some("4e420002"));
        assert_eq!(
            command.get("hidReport"),
            Some(&Value::Data(vec![1, 0, 0, 0]))
        );
    }

    #[test]
    fn ending_the_connections_ends_their_sessions() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let connections = Connections::default();
        let mut iphones = Vec::new();
        for _ in 0..2 {
            iphones.push(TcpStream::connect(address).unwrap());
            let (stream, peer) = listener.accept().unwrap();
            connections.add(peer, &stream, "first".into()).unwrap();
        }
        // One that ended on its own is left out.
        let _gone = TcpStream::connect(address).unwrap();
        let (stream, peer) = listener.accept().unwrap();
        connections.add(peer, &stream, "other".into()).unwrap();
        // Counted while open: the iAP2 link starts no session meanwhile.
        assert_eq!(connections.count(), 3);
        connections.remove(peer);
        assert_eq!(connections.count(), 2);

        assert_eq!(connections.end(), 2);
        assert_eq!(connections.count(), 0);
        for mut iphone in iphones {
            assert_eq!(
                iphone.read(&mut [0u8; 8]).unwrap(),
                0,
                "the iPhone sees its connection close"
            );
        }
        assert_eq!(connections.end(), 0);
    }
}

mod sound {
    use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    use crate::services::carplay::audio::*;
    use crate::services::carplay::crypto::{counter_nonce, seal};
    use crate::services::carplay::session::{AudioStream, Duck, Outside, MAIN_HIGH_AUDIO};
    use crate::services::carplay::streams::Streams;
    use crate::services::carplay::CarPlayConfig;

    const KEY: [u8; 32] = [7; 32];

    /// A packet as the iPhone sends it: RTP's header, the payload sealed,
    /// its tag, then the nonce.
    fn packet(key: &[u8; 32], sequence: u16, sample: u32, nonce: u64, payload: &[u8]) -> Vec<u8> {
        let mut header = vec![0x80, 0x60];
        header.extend(sequence.to_be_bytes());
        header.extend(sample.to_be_bytes());
        header.extend(0x1234_5678u32.to_be_bytes());
        let sealed = seal(key, &counter_nonce(nonce), &header[4..], payload).unwrap();
        [header, sealed, nonce.to_le_bytes().to_vec()].concat()
    }

    #[test]
    fn packets_open_with_their_streams_key() {
        let sealed = packet(&KEY, 513, 48_000, 9, &[1, 2, 3, 4]);
        assert_eq!(
            open_packet(&KEY, &sealed),
            Ok(Packet {
                sequence: 513,
                sample: 48_000,
                payload: vec![1, 2, 3, 4]
            })
        );
        assert!(open_packet(&[8; 32], &sealed).is_err());
        let mut tampered = sealed.clone();
        tampered[7] ^= 1;
        assert!(
            open_packet(&KEY, &tampered).is_err(),
            "the header is sealed in"
        );
        assert!(open_packet(&KEY, &sealed[..30]).is_err());
    }

    #[test]
    fn formats_are_audio_formats_bits() {
        let pcm = |rate, channels| {
            Some(Format {
                coding: Coding::Pcm,
                rate,
                channels,
            })
        };
        assert_eq!(format(0x10), pcm(16000, 1));
        assert_eq!(format(PCM_48K_STEREO), pcm(48000, 2));
        assert_eq!(
            format(AAC_LC_48K_STEREO),
            Some(Format {
                coding: Coding::AacLc,
                rate: 48000,
                channels: 2
            })
        );
        let opus = Some(Format {
            coding: Coding::Opus,
            rate: 48000,
            channels: 1,
        });
        assert_eq!(format(OPUS_16K_MONO), opus, "decoded at 48 kHz");
        assert_eq!(format(OPUS_24K_MONO), opus);
        assert_eq!(format(OPUS_48K_MONO), opus);
        assert_eq!(format(0x1_0000_0000), None);
        assert_eq!(pcm_samples(&[0x01, 0x02, 0xFF, 0xFE, 9]), [0x0102, -2]);
    }

    #[test]
    fn aac_frames_decode_behind_an_adts_header() {
        let stereo = format(AAC_LC_48K_STEREO).unwrap();
        assert_eq!(
            adts(&[0; 10], stereo),
            [0xFF, 0xF1, 0x4C, 0x80, 0x02, 0x3F, 0xFC, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        // A frame of stereo silence, as FFmpeg's encoder writes it, and of
        // the size the iPhone's first packet carries: 1024 samples a channel.
        let mut aac = Decoder::new(stereo).unwrap();
        let samples = aac.decode(&[0x21, 0x10, 0x04, 0x60, 0x8C, 0x1C]).unwrap();
        assert_eq!(samples.len(), 2 * 1024);
        assert!(samples.iter().all(|&sample| sample == 0));
        assert!(Decoder::new(format(PCM_48K_STEREO).unwrap()).is_err());
    }

    #[test]
    fn opus_packets_decode_to_48_khz_mono() {
        let mut opus = Decoder::new(format(OPUS_24K_MONO).unwrap()).unwrap();
        // 20 ms of silence, CELT, mono: the packet voice chat apps send.
        let silence = [0xF8, 0xFF, 0xFE];
        let samples = opus.decode(&silence).unwrap();
        assert_eq!(samples.len(), 960, "one channel, 20 ms at 48 kHz");
        assert!(samples.iter().all(|&sample| sample.abs() < 8));
        // An empty payload is skipped: it would end FFmpeg's stream.
        assert!(opus.decode(&[]).unwrap().is_empty());
        assert_eq!(opus.decode(&silence).unwrap().len(), 960);
    }

    #[test]
    fn calls_and_media_are_told_apart() {
        let stream = |kind, audio_type: &str| AudioStream {
            kind,
            audio_type: audio_type.into(),
            format: 0x10,
            microphone: None,
        };
        assert!(is_call(&stream(100, "telephony")));
        assert!(!is_call(&stream(100, "speechRecognition")));
        assert!(is_media(&stream(MAIN_HIGH_AUDIO, "default")));
        assert!(is_media(&stream(100, "media")));
        for (kind, audio_type) in [(100, "telephony"), (100, "default"), (101, "default")] {
            assert!(!is_media(&stream(kind, audio_type)), "{kind} {audio_type}");
        }
    }

    #[test]
    fn the_media_fades_with_the_frames_alsa_takes() {
        // Full: as it comes.
        let mut fader = Fader::at(1.0);
        assert!(fader.is_full());
        // Down to a quarter over four frames of two channels, each frame a
        // step lower.
        fader.fade(0.25, 4);
        assert!(!fader.is_full());
        let samples = [1000i16; 10];
        assert_eq!(
            fader.applied(&samples, 2),
            [813, 813, 625, 625, 438, 438, 250, 250, 250, 250]
        );
        // The fader moves only as far as ALSA took: two frames.
        assert_eq!(fader.gain(), 1.0);
        fader.advance(2);
        assert_eq!(fader.gain(), 0.625);
        fader.advance(100);
        assert_eq!(fader.gain(), 0.25);
        // Back up, and at once.
        fader.fade(1.0, 3);
        fader.advance(3);
        assert!(fader.is_full());
        fader.fade(0.1, 0);
        assert_eq!(fader.applied(&[-1000, 30000], 1), [-100, 3000]);
    }

    #[test]
    fn media_streams_follow_the_last_level_asked_for() {
        let ducking = Ducking::default();
        assert_eq!(ducking.latest(), (0, Duck::default()));
        let shared = ducking.clone();
        let duck = Duck {
            db: -20.0,
            ramp: Duration::from_millis(300),
        };
        shared.ask(Duck::default());
        shared.ask(duck);
        assert_eq!(ducking.latest(), (2, duck));
    }

    #[test]
    fn a_streams_packets_are_opened_and_counted() {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        let port = socket.local_addr().unwrap().port();
        let stream = AudioStream {
            kind: 100,
            audio_type: "telephony".into(),
            format: 0x10,
            microphone: None,
        };
        let on = Arc::new(AtomicBool::new(true));
        let following = {
            let on = on.clone();
            thread::spawn(move || {
                follow_audio(&socket, &stream, KEY, None, &Ducking::default(), &on)
            })
        };
        let iphone = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let to = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        // One the car cannot open, then the stream's, one of them missing.
        for sent in [
            packet(&[1; 32], 1, 0, 1, &[0; 640]),
            packet(&KEY, 2, 160, 2, &[0; 640]),
            packet(&KEY, 4, 480, 4, &[0; 640]),
        ] {
            iphone.send_to(&sent, to).unwrap();
        }
        thread::sleep(Duration::from_millis(500));
        on.store(false, Ordering::Relaxed);
        let tally = following.join().unwrap();
        assert_eq!(
            tally,
            Tally {
                packets: 2,
                refused: 1,
                lost: 1,
                ..Tally::default()
            }
        );
    }

    #[test]
    fn an_audio_stream_gets_a_data_and_a_control_port() {
        let mut streams = Streams::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 9)),
            CarPlayConfig::default(),
            None,
            0,
            "iPhone",
            None,
        );
        let media = AudioStream {
            kind: 102,
            audio_type: "media".into(),
            format: AAC_LC_48K_STEREO,
            microphone: None,
        };
        let (data, control) = streams.audio(&media, KEY).unwrap();
        assert!(data != 0 && control != 0 && data != control);
        streams.teardown(Some(vec![102]));
    }
}

mod microphone {
    use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    use crate::services::carplay::audio::*;
    use crate::services::carplay::microphone::*;
    use crate::services::carplay::session::{AudioStream, Microphone};

    const KEY: [u8; 32] = [9; 32];

    /// A 440 Hz tone at `rate`, from sample `from`.
    fn tone(rate: u32, from: usize, count: usize) -> Vec<i16> {
        (from..from + count)
            .map(|at| {
                let phase = at as f32 * 440.0 * std::f32::consts::TAU / rate as f32;
                (phase.sin() * 8000.0) as i16
            })
            .collect()
    }

    #[test]
    fn its_format_follows_setups_bit() {
        let opus = |rate| {
            Some(Format {
                coding: Coding::Opus,
                rate,
                channels: 1,
            })
        };
        assert_eq!(microphone_format(OPUS_16K_MONO), opus(16000));
        assert_eq!(microphone_format(OPUS_24K_MONO), opus(24000));
        assert_eq!(microphone_format(OPUS_48K_MONO), opus(48000));
        assert_eq!(microphone_format(0x10), format(0x10), "PCM, 16 kHz mono");
        assert_eq!(microphone_format(AAC_LC_48K_STEREO), None);
    }

    #[test]
    fn its_packets_open_as_the_iphones_do() {
        let sealed = seal_packet(&KEY, 100, 7, 480, 3, b"opus").unwrap();
        assert_eq!(&sealed[..12], [0x80, 100, 0, 7, 0, 0, 1, 0xE0, 0, 0, 0, 0]);
        assert_eq!(&sealed[sealed.len() - 8..], 3u64.to_le_bytes());
        assert_eq!(
            open_packet(&KEY, &sealed),
            Ok(Packet {
                sequence: 7,
                sample: 480,
                payload: b"opus".to_vec()
            })
        );
        assert!(open_packet(&[1; 32], &sealed).is_err());
    }

    #[test]
    fn opus_codes_20_ms_packets_that_decode_again() {
        let mut encoder = OpusEncoder::new(24000).unwrap();
        assert_eq!(encoder.samples(), 480, "20 ms at 24 kHz");
        assert!(encoder.encode(&[0; 100]).is_err());
        let mut decoder = Decoder::new(format(OPUS_24K_MONO).unwrap()).unwrap();
        let mut decoded = Vec::new();
        for packet in 0..10 {
            let packets = encoder.encode(&tone(24000, packet * 480, 480)).unwrap();
            for payload in packets {
                assert!(!payload.is_empty() && payload.len() < 400);
                decoded.extend(decoder.decode(&payload).unwrap());
            }
        }
        assert!(
            decoded.len() >= 8 * 960,
            "{} samples at 48 kHz",
            decoded.len()
        );
        let loudest = decoded.iter().map(|s| s.unsigned_abs()).max().unwrap();
        assert!(loudest > 4000, "the tone comes back: {loudest}");
    }

    #[test]
    fn a_silent_microphone_still_reaches_the_iphone() {
        // ALSA's null device: no sound card needed.
        let iphone = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        iphone
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let to = SocketAddr::from((Ipv4Addr::LOCALHOST, iphone.local_addr().unwrap().port()));
        let stream = AudioStream {
            kind: 100,
            audio_type: "speechRecognition".into(),
            format: OPUS_24K_MONO,
            microphone: Some(Microphone {
                port: to.port(),
                key: KEY,
            }),
        };
        let on = Arc::new(AtomicBool::new(true));
        let sending = {
            let on = on.clone();
            thread::spawn(move || send_microphone(&stream, KEY, to, "null", &on))
        };
        let mut buffer = [0u8; 2048];
        let first = iphone.recv(&mut buffer);
        on.store(false, Ordering::Relaxed);
        let sent = sending.join().unwrap();
        let length = first.expect("a packet from the car's microphone");
        let packet = open_packet(&KEY, &buffer[..length]).unwrap();
        assert_eq!((packet.sequence, packet.sample), (0, 0));
        assert_eq!(buffer[1], 100, "the stream's type as payload type");
        assert!(sent.packets >= 1 && sent.unsent == 0);
        assert_eq!(sent.peak, 0);
    }
}

#[test]
fn the_menu_ends_only_the_session_its_iphone_started() {
    use std::io::Read;
    use std::net::TcpStream;
    use std::time::{Duration, Instant};
    let dir =
        std::env::temp_dir().join(format!("navbridge-carplay-started-{}", std::process::id()));
    let accessory = super::Accessory::new(
        super::CarPlayConfig::default(),
        None,
        "NavBridge-984B".into(),
        &dir.join("carplay-key.json"),
    );
    let (first, other) = ("/org/bluez/hci0/dev_A", "/org/bluez/hci0/dev_B");
    let key = accessory.key.as_ref().unwrap();
    key.pair("A", &[1; 32], first).unwrap();
    key.pair("B", &[2; 32], other).unwrap();
    accessory.set_wireless(true);
    let starts = |iphone: &str| {
        let generation = accessory.wireless_generation(iphone).unwrap();
        accessory
            .listen(generation, iphone, &Restart::default(), || {
                let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                super::receiver::test_receiver(&accessory, listener)
            })
            .unwrap()
    };
    assert!(!accessory.end_session_of(first), "no session started");
    starts(first);
    assert!(!accessory.end_session_of(other));
    assert!(accessory.end_session_of(first));
    assert!(!accessory.end_session_of(first), "it has ended");
    assert!(
        key.paired("A").is_some(),
        "Disconnect must preserve pairing"
    );
    // Two phones have connections during a handover.
    let connect = |phone, expected| {
        let client = TcpStream::connect(("127.0.0.1", starts(phone))).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while accessory.connected() != expected {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        client
    };
    let mut a = connect(first, 1);
    let stale = accessory.wireless_generation(first).unwrap();
    let mut b = connect(other, 2);
    assert!(accessory.forget(first).unwrap());
    assert!(accessory
        .listen(stale, first, &Restart::default(), || panic!(
            "stale iAP2 start"
        ))
        .is_err());
    assert_eq!(a.read(&mut [0]).unwrap(), 0);
    assert_eq!(accessory.connected(), 1);
    assert!(!accessory.end_session_of(first));
    assert!(accessory.end_session_of(other));
    assert_eq!(b.read(&mut [0]).unwrap(), 0);
    assert!(key.paired("A").is_none());
    assert!(key.paired("B").is_some());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn display_restart_uses_the_same_iap2_link_without_new_availability() {
    use super::{
        receiver::{test_receiver, Receiver},
        Accessory, CarPlayConfig,
    };
    use std::io::Read;
    use std::net::{TcpListener, TcpStream};

    // Use real TCP connections and the real session controller. Only the
    // hotspot lookup, MFi chip and the iPhone are stand-ins.
    struct LocalHotspot {
        receiver: Receiver,
        view_busy: std::cell::Cell<bool>,
    }
    impl Hotspot for LocalHotspot {
        fn network(&self) -> Result<WifiConfiguration, String> {
            Ok(start_session().network)
        }
        fn session(&self, restart: &Restart) -> Result<StartSession, String> {
            self.receiver.expect_phone("phone", restart);
            Ok(StartSession {
                port: self.receiver.port,
                ..start_session()
            })
        }
        fn busy(&self) -> bool {
            self.receiver.connected() > 0 || self.view_busy.get()
        }
        fn held(&self) -> bool {
            false
        }
    }

    let dir =
        std::env::temp_dir().join(format!("navbridge-carplay-restart-{}", std::process::id()));
    let accessory = Accessory::new(
        CarPlayConfig::default(),
        None,
        "NavBridge".into(),
        &dir.join("carplay-key.json"),
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let hotspot = LocalHotspot {
        receiver: test_receiver(&accessory, listener).unwrap(),
        view_busy: std::cell::Cell::new(false),
    };
    let available = Message::new(
        CARPLAY_AVAILABILITY,
        vec![Parameter::group(1, &[Parameter::u8(0, 1)])],
    );
    let controller = || {
        Controller::new(
            Coprocessor::new(FakeChip::new(b"certificate")).unwrap(),
            identity(),
            [1, 2, 3, 4, 5, 6],
            Offer::default(),
        )
    };
    let mut link = controller();
    let mut other = controller();
    // Another link, even for this same phone, must not receive the restart.
    other.handle(&available, &hotspot).unwrap();
    let original = link.handle(&available, &hotspot).unwrap().0.unwrap();
    assert_eq!(original.id, CARPLAY_START_SESSION);
    let wait_for = |count| {
        let deadline = Instant::now() + Duration::from_secs(2);
        while hotspot.receiver.connected() != count {
            assert!(Instant::now() < deadline, "receiver connection count");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let connect = || {
        let stream = TcpStream::connect(address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        wait_for(1);
        stream
    };
    let mut stream = connect();
    assert_eq!(link.poll(&hotspot), None);
    hotspot.view_busy.set(true);
    hotspot.receiver.restart_session();
    hotspot.receiver.restart_session();
    assert_eq!(stream.read(&mut [0]).unwrap(), 0);
    wait_for(0);
    assert_eq!(
        link.poll(&hotspot),
        None,
        "old video worker still owns the view"
    );
    hotspot.view_busy.set(false);
    assert_eq!(other.poll(&hotspot), None);
    // Measure the pause from when the view returns, even if shutdown was slow.
    let idle = Instant::now();
    let ready = idle + Duration::from_secs(2);
    assert_eq!(link.poll_at(&hotspot, idle), None);
    assert_eq!(
        link.poll_at(&hotspot, ready - Duration::from_millis(1)),
        None
    );
    let (reply, note) = link.poll_at(&hotspot, ready).unwrap();
    assert_eq!(reply, Some(original));
    assert!(matches!(
        note,
        Note::SessionStarted {
            again: true,
            display_change: true,
            ..
        }
    ));
    assert_eq!(link.poll(&hotspot), None);
    // A crossing availability message must not send a duplicate start.
    assert_eq!(
        link.handle(&available, &hotspot).unwrap(),
        (None, Note::SessionStarting)
    );
    assert_eq!(link.poll(&hotspot), None);
    let stream = connect();
    assert_eq!(link.poll(&hotspot), None);
    drop(stream);
    wait_for(0);
    assert_eq!(link.poll(&hotspot), None, "ordinary disconnect");

    // If the phone connected on its own, do not send a redundant start.
    let old = connect();
    hotspot.receiver.restart_session();
    wait_for(0);
    drop(old);
    let idle = Instant::now();
    assert_eq!(link.poll_at(&hotspot, idle), None);
    // Even an explicit availability from the iPhone must respect the pause.
    assert_eq!(
        link.handle(&available, &hotspot).unwrap(),
        (None, Note::SessionStarting)
    );
    assert_eq!(link.poll_at(&hotspot, idle + Duration::from_secs(1)), None);
    let replacement = connect();
    assert_eq!(link.poll(&hotspot), None);
    drop(replacement);
    wait_for(0);
    assert_eq!(link.poll_at(&hotspot, idle + Duration::from_secs(3)), None);

    // A takeover or menu disconnect cancels an outstanding display restart.
    for takeover in [true, false] {
        let _stream = connect();
        hotspot.receiver.restart_session();
        wait_for(0);
        let idle = Instant::now();
        assert_eq!(link.poll_at(&hotspot, idle), None);
        assert_eq!(
            link.handle(&available, &hotspot).unwrap(),
            (None, Note::SessionStarting)
        );
        if takeover {
            hotspot.receiver.end_sessions();
        } else {
            assert!(hotspot.receiver.end_session_of("phone"));
        }
        assert_eq!(link.poll_at(&hotspot, idle + Duration::from_secs(3)), None);
    }
    drop(hotspot);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn wireless_off_closes_the_receiver_and_only_a_new_link_can_restart_it() {
    use super::{receiver::test_receiver, Accessory, CarPlayConfig};
    use std::io::Read;
    use std::net::{TcpListener, TcpStream};
    use std::thread;
    use std::time::{Duration, Instant};

    let dir = std::env::temp_dir().join(format!("navbridge-receiver-{}", std::process::id()));
    let accessory = Accessory::new(
        CarPlayConfig::default(),
        None,
        "NavBridge".into(),
        &dir.join("carplay-key.json"),
    );
    let start = |listener| test_receiver(&accessory, listener);
    let phone = "/org/bluez/hci0/dev_A";
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    accessory.set_wireless(true);
    let old = accessory.wireless_generation(phone).unwrap();
    let restart = Restart::default();
    let port = accessory
        .listen(old, phone, &restart, || start(listener))
        .unwrap();
    assert_eq!(port, address.port());
    let mut client = TcpStream::connect(address).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while accessory.connected() == 0 {
        assert!(
            Instant::now() < deadline,
            "receiver did not accept the phone"
        );
        thread::sleep(Duration::from_millis(5));
    }
    accessory
        .wireless
        .lock()
        .unwrap()
        .receiver
        .as_ref()
        .unwrap()
        .restart_session();
    assert!(restart.pending());
    accessory.set_wireless(false);
    assert!(!restart.pending());
    assert_eq!(client.read(&mut [0]).unwrap(), 0);
    assert!(TcpStream::connect(address).is_err());
    assert!(!accessory.end_session_of(phone));
    let late = || {
        accessory.listen(old, phone, &restart, || {
            panic!("stale iAP2 link started a receiver")
        })
    };
    assert!(late().is_err());
    accessory.set_wireless(true);
    assert!(late().is_err());
    let new = accessory.wireless_generation(phone).unwrap();
    let listener = TcpListener::bind(address).unwrap();
    assert_eq!(
        accessory
            .listen(new, phone, &restart, || start(listener))
            .unwrap(),
        port
    );
    // Disconnecting just one iPhone leaves the receiver listening.
    assert!(accessory.end_session_of(phone));
    drop(TcpStream::connect(address).unwrap());
    accessory.set_wireless(false);
    assert!(TcpStream::connect(address).is_err());
    // Stopping while accept is idle must also release the port.
    accessory.set_wireless(true);
    let idle = accessory.wireless_generation(phone).unwrap();
    let listener = TcpListener::bind(address).unwrap();
    accessory
        .listen(idle, phone, &restart, || start(listener))
        .unwrap();
    accessory.set_wireless(false);
    assert!(TcpListener::bind(address).is_ok());
    std::fs::remove_dir_all(dir).unwrap();
}
