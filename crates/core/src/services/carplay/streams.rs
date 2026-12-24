//! The session's sockets past the control channel, as SETUP opens them:
//! the event channel, timing, and the screen and audio streams. Each runs on
//! its own thread until the iPhone closes it, TEARDOWN ends its stream, or
//! the session ends.
//!
//! - Events: the iPhone connects to the car's port. The channel is sealed as
//!   the control channel is (`channel`), with the Events keys, and carries
//!   RTSP's shape both ways: the car answers each of the iPhone's requests
//!   200, and sends its own, as POST /command with a property list, such as
//!   forceKeyFrame when the decoder needs a keyframe.
//! - Timing: UDP, AirTunes' 32-byte packets: 0x80, the kind (210 a request,
//!   211 an answer), 7 as a big-endian u16, four zero bytes, then three NTP
//!   times: an answer's echo of the request's time, the time the request
//!   came, and the time it was answered or, in a request, sent. The car
//!   answers the iPhone's requests and asks its own every second.
//! - Screen: the iPhone connects to the car's port. Each message is a
//!   128-byte header (the body's size, four bytes little-endian, then an
//!   opcode: 1 the codec's configuration, 0 a frame, 5 a report each second,
//!   which LIVI ignores too) and its body. Frames are sealed with
//!   ChaCha20-Poly1305 under the stream's key, the whole header their
//!   associated data and their number their nonce; the rest is plain. The
//!   configuration is the decoder configuration record, avcC's or hvcC's, by
//!   itself or, as iOS 27 sends H.265's, inside its MP4 sample entry; each
//!   frame is its NAL units, each after its length. Both become Annex B's for
//!   the projection's decoder (`AnnexB`), and the main screen shows in the
//!   projection's view.
//! - Audio: UDP data and control ports. The data port's packets play on the
//!   car's speakers (`audio`); the control port's are counted. The media
//!   streams follow the level the iPhone's duckAudio and unduckAudio ask
//!   for, on either channel.

use std::io::{self, BufReader, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tracing::{debug, info, warn};

use super::audio::{follow_audio, Devices, Ducking};
use super::bplist::{self, dict, Value};
use super::channel::{Opener, Sealer};
use super::crypto::{counter_nonce, open, TAG};
use super::input;
use super::keys::hex;
use super::mfi::{Coprocessor, I2cRegisters};
use super::microphone::send_microphone;
use super::receiver::{read_request, response, shown_body, Request};
use super::session::{
    command, AudioStream, Command, Outside, MAIN_SCREEN, PLIST_TYPE, SCREEN_UUID,
};
use super::CarPlayConfig;
use crate::services::android_auto::{LentScreen, ProjectionScreen};
use crate::services::video::PushResult;
use navbridge_common::VideoCodec;

/// How long a port waits for the iPhone to connect.
const ACCEPT_WAIT: Duration = Duration::from_secs(30);
/// How often a waiting thread looks whether its stream is still wanted.
const POLL: Duration = Duration::from_millis(250);
/// How often the car asks the iPhone's time.
const TIMING_EVERY: Duration = Duration::from_secs(1);
/// How often a stream's counts are logged.
const TALLY_EVERY: Duration = Duration::from_secs(10);

/// What a read gives once the stream's thread is to stop.
const ENDED: &str = "ended by the session";

/// The event channel's keys, by name: the iPhone seals with the first, the
/// car with the second, as LIVI has them.
const EVENT_KEYS: [&str; 2] = ["Events-Read-Encryption-Key", "Events-Write-Encryption-Key"];

/// The projection's view goes by this session's name.
const SESSION: &str = "CarPlay";

pub struct Streams {
    /// The iPhone, as the control channel's peer.
    iphone: SocketAddr,
    mfi: CarPlayConfig,
    /// Where the main screen shows, and what to ask the iPhone with.
    show: Show,
    /// ALSA's devices for the iPhone's sound and the car's microphone; None,
    /// neither is used.
    sound: Option<Devices>,
    /// Each thread's switch, with its stream's type: None for the session's
    /// own (events, timing).
    running: Vec<(Option<i128>, Arc<AtomicBool>)>,
}

impl Streams {
    /// For the iPhone `phone` at `iphone`, with the coprocessor `mfi` finds;
    /// its main screen shows in `screen`, where it leaves `margin` columns
    /// black, half on each side; its sound plays, and the car's microphone is
    /// captured, on ALSA's `sound` devices.
    pub fn new(
        iphone: SocketAddr,
        mfi: CarPlayConfig,
        screen: Option<ProjectionScreen>,
        margin: u32,
        phone: &str,
        sound: Option<Devices>,
    ) -> Self {
        Self {
            iphone,
            mfi,
            show: Show {
                screen,
                margin,
                phone: phone.into(),
                events: EventChannel::default(),
                ducking: Ducking::default(),
            },
            sound,
            running: Vec::new(),
        }
    }

    fn spawn(
        &mut self,
        name: &str,
        kind: Option<i128>,
        run: impl FnOnce(&AtomicBool) + Send + 'static,
    ) -> Result<(), String> {
        let on = Arc::new(AtomicBool::new(true));
        self.running.push((kind, on.clone()));
        thread::Builder::new()
            .name(name.into())
            .spawn(move || run(&on))
            .map(drop)
            .map_err(|e| format!("{name}: {e}"))
    }
}

/// The session's end ends its streams.
impl Drop for Streams {
    fn drop(&mut self) {
        self.teardown(None);
    }
}

impl Outside for Streams {
    type Registers = I2cRegisters;

    fn coprocessor(&mut self) -> io::Result<Coprocessor<I2cRegisters>> {
        let (registers, _) = I2cRegisters::probe(&self.mfi.mfi_bus, &self.mfi.mfi_addresses())?;
        Coprocessor::new(registers)
    }

    fn events(&mut self, keys: [[u8; 32]; 2]) -> Result<u16, String> {
        let (listener, port) = listen()?;
        let show = self.show.clone();
        self.spawn("carplay-events", None, move |on| {
            if let Some(stream) = accept(&listener, on, "event channel") {
                follow_events(stream, keys, &show, on);
            }
        })?;
        Ok(port)
    }

    fn timing(&mut self, iphone: Option<u16>) -> Result<u16, String> {
        let (socket, port) = udp()?;
        // The iPhone's address keeps its scope: it is link-local.
        let iphone = iphone.map(|port| {
            let mut address = self.iphone;
            address.set_port(port);
            address
        });
        self.spawn("carplay-timing", None, move |on| {
            keep_time(&socket, iphone, on)
        })?;
        Ok(port)
    }

    fn screen(&mut self, kind: i128, key: [u8; 32]) -> Result<u16, String> {
        let (listener, port) = listen()?;
        let show = self.show.clone();
        self.spawn("carplay-screen", Some(kind), move |on| {
            if let Some(stream) = accept(&listener, on, "screen stream") {
                follow_screen(stream, kind, key, &show, on);
            }
        })?;
        Ok(port)
    }

    fn audio(&mut self, stream: &AudioStream, key: [u8; 32]) -> Result<(u16, u16), String> {
        let kind = stream.kind;
        let (data, data_port) = udp()?;
        let (control, control_port) = udp()?;
        if let (Some(microphone), Some(sound)) = (&stream.microphone, &self.sound) {
            // The iPhone's address, its scope kept, at its port.
            let mut to = self.iphone;
            to.set_port(microphone.port);
            let (stream, key, device) = (stream.clone(), microphone.key, sound.capture.clone());
            self.spawn("carplay-mic", Some(kind), move |on| {
                send_microphone(&stream, key, to, &device, on);
            })?;
        }
        let (sound, ducking) = (self.sound.clone(), self.show.ducking.clone());
        let stream = stream.clone();
        self.spawn("carplay-audio", Some(kind), move |on| {
            follow_audio(&data, &stream, key, sound.as_ref(), &ducking, on);
        })?;
        self.spawn("carplay-audio", Some(kind), move |on| {
            count_datagrams(&control, kind, "control", on)
        })?;
        Ok((data_port, control_port))
    }

    fn teardown(&mut self, kinds: Option<Vec<i128>>) {
        self.running.retain(|(kind, on)| {
            let ends = match (&kinds, kind) {
                (None, _) => true,
                (Some(kinds), Some(kind)) => kinds.contains(kind),
                (Some(_), None) => false,
            };
            if ends {
                on.store(false, Ordering::Relaxed);
            }
            !ends
        });
    }

    fn command(&mut self, command: Command) {
        self.show.command(command);
    }
}

fn listen() -> Result<(TcpListener, u16), String> {
    let listener = TcpListener::bind((Ipv6Addr::UNSPECIFIED, 0))
        .or_else(|_| TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)))
        .map_err(|e| format!("listen: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    Ok((listener, port))
}

/// A UDP socket, its reads waiting [`POLL`] at most.
fn udp() -> Result<(UdpSocket, u16), String> {
    let socket = UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0))
        .or_else(|_| UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)))
        .map_err(|e| format!("UDP: {e}"))?;
    socket
        .set_read_timeout(Some(POLL))
        .map_err(|e| e.to_string())?;
    let port = socket.local_addr().map_err(|e| e.to_string())?.port();
    Ok((socket, port))
}

fn timed_out(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

/// The iPhone's connection to `listener`, if it comes within
/// [`ACCEPT_WAIT`] while `on` holds; its reads wait [`POLL`] at most.
fn accept(listener: &TcpListener, on: &AtomicBool, what: &str) -> Option<TcpStream> {
    if let Err(e) = listener.set_nonblocking(true) {
        warn!(%e, what, "CarPlay: the port cannot wait for the iPhone");
        return None;
    }
    let deadline = Instant::now() + ACCEPT_WAIT;
    while on.load(Ordering::Relaxed) && Instant::now() < deadline {
        match listener.accept() {
            Ok((stream, peer)) => {
                info!(%peer, what, "CarPlay: the iPhone connected");
                let ready = stream
                    .set_nonblocking(false)
                    .and_then(|()| stream.set_read_timeout(Some(POLL)));
                if let Err(e) = ready {
                    warn!(%e, what, "CarPlay: the iPhone's connection cannot be read");
                    return None;
                }
                return Some(stream);
            }
            Err(e) if timed_out(&e) => thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                warn!(%e, what, "CarPlay: the iPhone's connection failed");
                return None;
            }
        }
    }
    if on.load(Ordering::Relaxed) {
        warn!(
            what,
            seconds = ACCEPT_WAIT.as_secs(),
            "CarPlay: the iPhone did not connect"
        );
    }
    None
}

/// A connection read until its thread is to stop: a read that times out is
/// made again while `on` holds.
struct Until<'a> {
    stream: TcpStream,
    on: &'a AtomicBool,
}

impl Read for Until<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        // A busy iPhone may keep sending frames after the control socket
        // closes. Teardown must also stop reads that never time out.
        while self.on.load(Ordering::Relaxed) {
            match self.stream.read(buffer) {
                Err(e) if timed_out(&e) => continue,
                result => return result,
            }
        }
        Err(io::Error::other(ENDED))
    }
}

/// The car's side of the event channel, once the iPhone opens it: the car's
/// answers and its own requests, sealed in one sequence.
#[derive(Clone, Default)]
pub struct EventChannel(Arc<Mutex<Option<EventWriter>>>);

struct EventWriter {
    stream: TcpStream,
    sealer: Sealer,
    /// The car's last request's sequence number.
    sequence: u64,
}

impl EventChannel {
    /// Writes to `stream`, sealed with `key`.
    pub fn open(&self, stream: TcpStream, key: [u8; 32]) {
        *self.0.lock().unwrap() = Some(EventWriter {
            stream,
            sealer: Sealer::new(key),
            sequence: 0,
        });
    }

    pub fn close(&self) {
        self.0.lock().unwrap().take();
    }

    /// Writes what `plain` makes, given the car's last request's sequence
    /// number, sealed; false while the channel is not open.
    fn write(&self, plain: impl FnOnce(&mut u64) -> Vec<u8>) -> Result<bool, String> {
        let mut writer = self.0.lock().unwrap();
        let Some(writer) = writer.as_mut() else {
            return Ok(false);
        };
        let sealed = writer.sealer.seal(&plain(&mut writer.sequence))?;
        writer
            .stream
            .write_all(&sealed)
            .map_err(|e| e.to_string())?;
        Ok(true)
    }

    /// Answers the iPhone's `request` 200.
    fn answer(&self, request: &Request) -> Result<bool, String> {
        self.write(|_| response(request, "200 OK", None, &[]))
    }

    /// Sends the iPhone `command`, POST /command with it as its body; false
    /// while the channel is not open.
    pub fn command(&self, command: &Value) -> Result<bool, String> {
        self.write(|sequence| {
            *sequence += 1;
            command_request(*sequence, command)
        })
    }
}

/// POST /command with `command` as its property list, the car's request
/// number `sequence`.
pub fn command_request(sequence: u64, command: &Value) -> Vec<u8> {
    let body = bplist::encode(command);
    let head = format!(
        "POST /command RTSP/1.0\r\nContent-Type: {PLIST_TYPE}\r\nContent-Length: {}\r\nCSeq: {sequence}\r\n\r\n",
        body.len()
    );
    [head.into_bytes(), body].concat()
}

/// Asks the iPhone for a keyframe of the screen `uuid`.
pub fn force_keyframe(uuid: &str) -> Value {
    dict([
        ("type", "forceKeyFrame".into()),
        ("params", dict([("uuid", uuid.into())])),
    ])
}

/// Reads the event channel until it closes: the iPhone's requests, each
/// answered 200, and its answers to the car's. The car seals what it writes
/// with `keys`' second; the iPhone seals with the first, though the second
/// is tried too, and the log names the one that opens.
fn follow_events(stream: TcpStream, keys: [[u8; 32]; 2], show: &Show, on: &AtomicBool) {
    let channel = &show.events;
    match stream.try_clone() {
        Ok(writer) => channel.open(writer, keys[1]),
        Err(e) => return warn!(%e, "CarPlay: the event channel cannot be written"),
    }
    let mut reader = BufReader::new(Opener::either(Until { stream, on }, &keys));
    let mut named = false;
    loop {
        let request = match read_request(&mut reader) {
            Ok(Some(request)) => request,
            Ok(None) => {
                info!("CarPlay: the event channel closed");
                break;
            }
            Err(e) => {
                warn!(%e, "CarPlay: the event channel ended");
                break;
            }
        };
        if !named {
            named = true;
            let chosen = reader.get_ref().chosen().unwrap_or(0);
            info!(
                iphone = EVENT_KEYS[chosen],
                "CarPlay: the iPhone seals the event channel with"
            );
        }
        // The iPhone's answers to the car's requests: only a refusal is worth
        // a line.
        if request.is_answer() {
            if request.path == "200" {
                debug!(answer = %request.describe(), "CarPlay: the iPhone answered on the event channel");
            } else {
                warn!(answer = %request.describe(), body = %shown_body(&request), "CarPlay: the iPhone refused a request");
            }
            continue;
        }
        info!(
            request = %request.describe(),
            body = %shown_body(&request),
            "CarPlay: event from the iPhone"
        );
        if let Some(command) = command(&request) {
            show.command(command);
        }
        if let Err(e) = channel.answer(&request) {
            warn!(%e, "CarPlay: the event channel could not be answered");
            break;
        }
    }
    channel.close();
}

pub const TIMING_PACKET: usize = 32;
pub const TIMING_REQUEST: u8 = 210;
pub const TIMING_ANSWER: u8 = 211;
/// Seconds from 1900, NTP's start, to 1970.
const NTP_EPOCH: u64 = 2_208_988_800;

/// `time` as NTP has it: seconds from 1900 in the high 32 bits, their
/// fraction in the low.
pub fn ntp(time: SystemTime) -> u64 {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let fraction = (u64::from(since.subsec_nanos()) << 32) / 1_000_000_000;
    (since.as_secs() + NTP_EPOCH) << 32 | fraction
}

fn timing_packet(kind: u8, times: [u64; 3]) -> [u8; TIMING_PACKET] {
    let mut packet = [0u8; TIMING_PACKET];
    packet[..4].copy_from_slice(&[0x80, kind, 0x00, 0x07]);
    for (at, time) in times.into_iter().enumerate() {
        packet[8 + 8 * at..16 + 8 * at].copy_from_slice(&time.to_be_bytes());
    }
    packet
}

fn timing_time(packet: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(packet[at..at + 8].try_into().unwrap())
}

/// The car's request, sent at `t1`.
pub fn timing_request(t1: u64) -> [u8; TIMING_PACKET] {
    timing_packet(TIMING_REQUEST, [0, 0, t1])
}

/// The answer to `packet`, if it is a request, which came at `t2` and is
/// answered at `t3`.
pub fn timing_answer(packet: &[u8], t2: u64, t3: u64) -> Option<[u8; TIMING_PACKET]> {
    if packet.len() < TIMING_PACKET || packet[1] != TIMING_REQUEST {
        return None;
    }
    Some(timing_packet(
        TIMING_ANSWER,
        [timing_time(packet, 24), t2, t3],
    ))
}

/// From `packet`, if it answers the car's request sent at `t1`, got at
/// `t4`: the iPhone's clock less the car's, and the round trip less the
/// iPhone's time over it, in seconds.
pub fn timing_measure(packet: &[u8], t1: u64, t4: u64) -> Option<(f64, f64)> {
    if packet.len() < TIMING_PACKET || packet[1] != TIMING_ANSWER || timing_time(packet, 8) != t1 {
        return None;
    }
    let (t2, t3) = (timing_time(packet, 16), timing_time(packet, 24));
    let [t1, t2, t3, t4] = [t1, t2, t3, t4].map(i128::from);
    let seconds = |n: i128| n as f64 / (1u64 << 32) as f64;
    Some((
        seconds(((t2 - t1) + (t3 - t4)) / 2),
        seconds((t4 - t1) - (t3 - t2)),
    ))
}

fn ntp_now() -> u64 {
    ntp(SystemTime::now())
}

/// Answers the iPhone's timing requests, and asks its own of `iphone`
/// every second, until the session ends.
fn keep_time(socket: &UdpSocket, iphone: Option<SocketAddr>, on: &AtomicBool) {
    let mut next = Instant::now();
    let mut asked = None;
    let (mut answered, mut measured) = (0u64, 0u64);
    let mut buffer = [0u8; 256];
    while on.load(Ordering::Relaxed) {
        if let Some(iphone) = iphone.filter(|_| Instant::now() >= next) {
            let t1 = ntp_now();
            match socket.send_to(&timing_request(t1), iphone) {
                Ok(_) => asked = Some(t1),
                Err(e) => debug!(%e, "CarPlay: a timing request was not sent"),
            }
            next = Instant::now() + TIMING_EVERY;
        }
        let (length, from) = match socket.recv_from(&mut buffer) {
            Ok(got) => got,
            Err(e) if timed_out(&e) => continue,
            Err(e) => return warn!(%e, "CarPlay: timing ended"),
        };
        let came = ntp_now();
        let packet = &buffer[..length];
        if let Some(answer) = timing_answer(packet, came, ntp_now()) {
            if let Err(e) = socket.send_to(&answer, from) {
                debug!(%e, "CarPlay: a timing answer was not sent");
            }
            answered += 1;
            if answered == 1 {
                info!(%from, "CarPlay: the iPhone asks the car's time");
            }
        } else if let Some((offset, delay)) = asked.and_then(|t1| timing_measure(packet, t1, came))
        {
            asked = None;
            measured += 1;
            let (offset_ms, delay_ms) = (offset * 1000.0, delay * 1000.0);
            if measured == 1 {
                info!(offset_ms, delay_ms, "CarPlay: the iPhone's time");
            } else {
                debug!(offset_ms, delay_ms, "CarPlay: the iPhone's time");
            }
        }
    }
    info!(answered, measured, "CarPlay: timing ended");
}

pub const SCREEN_HEADER: usize = 128;
pub const SCREEN_FRAME: u8 = 0;
pub const SCREEN_CONFIG: u8 = 1;
/// A screen message's body, at most.
const MAX_SCREEN_BODY: usize = 8 * 1024 * 1024;

/// The next screen message, its header and body, or None once the stream
/// closes between messages.
pub fn read_screen_message(
    reader: &mut impl Read,
) -> io::Result<Option<([u8; SCREEN_HEADER], Vec<u8>)>> {
    let mut header = [0u8; SCREEN_HEADER];
    if reader.read(&mut header[..1])? == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut header[1..])?;
    let size = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
    if size > MAX_SCREEN_BODY {
        let what = format!("a screen message of {size} bytes");
        return Err(io::Error::new(io::ErrorKind::InvalidData, what));
    }
    let mut body = vec![0; size];
    reader.read_exact(&mut body)?;
    Ok(Some((header, body)))
}

/// What a screen message holds.
#[derive(Debug, PartialEq, Eq)]
pub enum Screen {
    /// The codec's configuration, as it came: for `AnnexB::configure`.
    Config(Vec<u8>),
    Frame(Vec<u8>),
    /// A frame that does not open, dropped.
    Refused,
    Other(u8),
}

/// The screen stream's messages, opened in turn.
pub struct ScreenStream {
    key: [u8; 32],
    /// The next frame's number.
    counter: u64,
}

impl ScreenStream {
    pub fn new(key: [u8; 32]) -> Self {
        Self { key, counter: 0 }
    }

    pub fn open(&mut self, header: &[u8; SCREEN_HEADER], body: Vec<u8>) -> Screen {
        match header[4] {
            SCREEN_CONFIG => Screen::Config(body),
            // Too short to be sealed: plain.
            SCREEN_FRAME if body.len() < TAG => Screen::Frame(body),
            SCREEN_FRAME => match open(&self.key, &counter_nonce(self.counter), header, &body) {
                Ok(plain) => {
                    self.counter += 1;
                    Screen::Frame(plain)
                }
                Err(_) => Screen::Refused,
            },
            opcode => Screen::Other(opcode),
        }
    }
}

/// Annex B's start code, before each NAL unit.
const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// The screen's video as the projection's decoder takes it, Annex B's: each
/// NAL unit after a start code, and each keyframe after the parameter sets.
#[derive(Debug)]
pub struct AnnexB {
    pub codec: VideoCodec,
    /// The bytes of each NAL unit's length, in a frame.
    length_size: usize,
    /// H.264's SPS and PPS, or H.265's VPS, SPS and PPS, each after a start
    /// code.
    pub parameter_sets: Vec<u8>,
}

impl AnnexB {
    /// From the codec's configuration: avcC's record or hvcC's, alone, in its
    /// MP4 box, or in the sample entry that holds the box, as iOS 27 sends
    /// H.265's; None if it is neither.
    pub fn configure(config: &[u8]) -> Option<Self> {
        match config.get(4..8) {
            Some(b"avc1" | b"avc3" | b"hvc1" | b"hev1") => Self::sample_entry(config),
            Some(b"avcC") => Self::avcc(&config[8..]),
            Some(b"hvcC") => Self::hvcc(&config[8..]),
            _ => Self::avcc(config).or_else(|| Self::hvcc(config)),
        }
    }

    /// VisualSampleEntry (ISO/IEC 14496-12): its size and kind, 78 bytes of
    /// the picture's size and format, then boxes, each its size, its kind and
    /// its contents. The configuration is one of them; others, as the
    /// colours', are left.
    fn sample_entry(entry: &[u8]) -> Option<Self> {
        let mut at = 86;
        loop {
            let size = u32::from_be_bytes(entry.get(at..at + 4)?.try_into().unwrap()) as usize;
            let contents = entry.get(at + 8..at.checked_add(size)?)?;
            match &entry[at + 4..at + 8] {
                b"avcC" => return Self::avcc(contents),
                b"hvcC" => return Self::hvcc(contents),
                _ => at += size,
            }
        }
    }

    /// AVCDecoderConfigurationRecord (ISO/IEC 14496-15): version 1, the
    /// profile, its compatibility and the level, the length size less one in
    /// the low bits of the fifth byte, then the SPS and the PPS, each counted,
    /// each after its length. High profiles' extension after them is left.
    fn avcc(record: &[u8]) -> Option<Self> {
        let mut units = Units { record, at: 5 };
        if *record.first()? != 1 {
            return None;
        }
        let length_size = usize::from(record.get(4)? & 3) + 1;
        let mut parameter_sets = Vec::new();
        let sps = units.byte()? & 0x1F;
        for _ in 0..sps {
            let sps = units.unit()?;
            // A sequence parameter set's NAL type.
            if sps.first()? & 0x1F != 7 {
                return None;
            }
            parameter_sets.extend(START_CODE.iter().chain(sps));
        }
        for _ in 0..units.byte()? {
            parameter_sets.extend(START_CODE.iter().chain(units.unit()?));
        }
        (sps > 0).then_some(Self {
            codec: VideoCodec::H264,
            length_size,
            parameter_sets,
        })
    }

    /// HEVCDecoderConfigurationRecord: version 1, 21 bytes of the stream's
    /// profile and format, the length size less one in the low bits of the
    /// 22nd, then arrays of NAL units, each of one type, counted on two
    /// bytes, each unit after its length.
    fn hvcc(record: &[u8]) -> Option<Self> {
        let mut units = Units { record, at: 22 };
        if *record.first()? != 1 {
            return None;
        }
        let length_size = usize::from(record.get(21)? & 3) + 1;
        let mut parameter_sets = Vec::new();
        for _ in 0..units.byte()? {
            units.byte()?;
            for _ in 0..units.length()? {
                parameter_sets.extend(START_CODE.iter().chain(units.unit()?));
            }
        }
        (!parameter_sets.is_empty()).then_some(Self {
            codec: VideoCodec::H265,
            length_size,
            parameter_sets,
        })
    }

    /// A frame, each NAL unit after its length, as an access unit, and
    /// whether it is a keyframe, which comes after the parameter sets; None
    /// if its lengths do not hold.
    pub fn access_unit(&self, frame: &[u8]) -> Option<(Vec<u8>, bool)> {
        let mut nal_units = Vec::with_capacity(frame.len() + 16);
        let mut keyframe = false;
        let mut at = 0;
        while at < frame.len() {
            let length = frame
                .get(at..at + self.length_size)?
                .iter()
                .fold(0usize, |length, byte| length << 8 | usize::from(*byte));
            at += self.length_size;
            let unit = frame.get(at..at.checked_add(length)?)?;
            keyframe |= match self.codec {
                VideoCodec::H264 => unit.first()? & 0x1F == 5,
                VideoCodec::H265 => (16..=21).contains(&(unit.first()? >> 1 & 0x3F)),
            };
            nal_units.extend(START_CODE.iter().chain(unit));
            at += length;
        }
        if keyframe {
            nal_units.splice(0..0, self.parameter_sets.iter().copied());
        }
        Some((nal_units, keyframe))
    }
}

/// A decoder configuration record, read in turn.
struct Units<'a> {
    record: &'a [u8],
    at: usize,
}

impl<'a> Units<'a> {
    fn byte(&mut self) -> Option<u8> {
        let byte = *self.record.get(self.at)?;
        self.at += 1;
        Some(byte)
    }

    /// Two bytes, big-endian.
    fn length(&mut self) -> Option<usize> {
        Some(usize::from(self.byte()?) << 8 | usize::from(self.byte()?))
    }

    /// A NAL unit after its length.
    fn unit(&mut self) -> Option<&'a [u8]> {
        let length = self.length()?;
        let unit = self.record.get(self.at..self.at + length)?;
        self.at += length;
        Some(unit).filter(|unit| !unit.is_empty())
    }
}

/// A frame's NAL unit types, if it is in AVCC's form (each unit after its
/// length, four bytes big-endian).
pub fn nal_types(frame: &[u8], hevc: bool) -> Option<Vec<u8>> {
    let mut types = Vec::new();
    let mut at = 0;
    while at < frame.len() {
        let length = u32::from_be_bytes(frame.get(at..at + 4)?.try_into().unwrap()) as usize;
        let first = *frame.get(at + 4)?;
        if length == 0 || length > frame.len() - at - 4 {
            return None;
        }
        types.push(if hevc {
            first >> 1 & 0x3F
        } else {
            first & 0x1F
        });
        at += 4 + length;
    }
    Some(types)
}

/// Where the main screen shows, for the iPhone `phone`, the event channel,
/// to ask it for keyframes, and the level its media plays at.
#[derive(Clone)]
struct Show {
    /// None where there is no projection, as in tests.
    screen: Option<ProjectionScreen>,
    /// The columns the iPhone leaves black, half on each side, as GET /info
    /// said: 160 on a 4:3 panel.
    margin: u32,
    phone: String,
    events: EventChannel,
    ducking: Ducking,
}

impl Show {
    /// Carries out the iPhone's `command`, from either channel.
    fn command(&self, command: Command) {
        match command {
            Command::CarScreen => self.car_screen(),
            Command::Duck(duck) => {
                let ramp_ms = duck.ramp.as_millis() as u64;
                if duck.level() < 1.0 {
                    info!(
                        volume_db = duck.db,
                        ramp_ms, "CarPlay: the iPhone turns its media down"
                    );
                } else {
                    info!(ramp_ms, "CarPlay: the iPhone brings its media back up");
                }
                self.ducking.ask(duck);
            }
        }
    }

    /// The iPhone asks for the car's own screen: CarPlay keeps its screen,
    /// and the car shows the navigation's picture.
    fn car_screen(&self) {
        info!("CarPlay: the iPhone asks for the car's own screen");
        if let Some(screen) = &self.screen {
            screen.ask_for_car_screen();
        }
    }

    /// The projection's view, unless another phone has it.
    fn lend(&self) -> Option<LentScreen> {
        let lent = self.screen.as_ref()?.lend(&self.phone, SESSION);
        lent.inspect_err(|e| warn!(%e, "CarPlay: the iPhone's screen is not shown"))
            .ok()
    }

    /// Asks the iPhone for a keyframe of the main screen, the one the car
    /// offers.
    fn ask_keyframe(&self, kind: i128) {
        match self.events.command(&force_keyframe(SCREEN_UUID)) {
            Ok(true) => info!(kind, "CarPlay: asked the iPhone for a keyframe"),
            Ok(false) => warn!(
                kind,
                "CarPlay: no event channel to ask the iPhone for a keyframe"
            ),
            Err(e) => warn!(%e, kind, "CarPlay: the iPhone could not be asked for a keyframe"),
        }
    }
}

/// Reads the screen stream until it closes. The main screen shows in the
/// projection's view while the stream lasts: from its first keyframe on, as
/// a decoder needs.
fn follow_screen(stream: TcpStream, kind: i128, key: [u8; 32], show: &Show, on: &AtomicBool) {
    if let Err(e) = stream.set_nodelay(true) {
        debug!(%e, "CarPlay: the screen stream waits to acknowledge");
    }
    let mut reader = BufReader::with_capacity(64 * 1024, Until { stream, on });
    let mut screen = ScreenStream::new(key);
    let mut video: Option<AnnexB> = None;
    let mut lent: Option<LentScreen> = None;
    // Frames before a keyframe are dropped; the iPhone is asked for one once.
    let (mut keyed, mut asked) = (false, false);
    let (mut frames, mut bytes, mut refused, mut others, mut unreadable) =
        (0u64, 0u64, 0u64, 0u64, 0u64);
    let mut logged = Instant::now();
    while on.load(Ordering::Relaxed) {
        let (header, body) = match read_screen_message(&mut reader) {
            Ok(Some(message)) => message,
            Ok(None) => {
                info!(kind, "CarPlay: the screen stream closed");
                break;
            }
            Err(e) => {
                warn!(%e, kind, "CarPlay: the screen stream ended");
                break;
            }
        };
        let shown_header = hex(&header[..32]);
        match screen.open(&header, body) {
            Screen::Config(config) => {
                video = AnnexB::configure(&config);
                let Some(annex) = &video else {
                    warn!(
                        kind,
                        config = %hex(&config),
                        header = %shown_header,
                        "CarPlay: the screen's codec configuration is neither avcC's nor hvcC's"
                    );
                    continue;
                };
                info!(
                    kind,
                    codec = ?annex.codec,
                    parameter_sets = %hex(&annex.parameter_sets),
                    header = %shown_header,
                    "CarPlay: the screen's codec"
                );
                if lent.is_none() && kind == MAIN_SCREEN {
                    lent = show.lend();
                    if let Some(input) = lent.as_mut().and_then(LentScreen::take_input) {
                        input::follow_input(input, show.events.clone(), show.margin);
                    }
                }
                if let Some(lent) = &lent {
                    lent.set_codec(annex.codec);
                }
                (keyed, asked) = (false, false);
            }
            Screen::Frame(frame) => {
                frames += 1;
                bytes += frame.len() as u64;
                let hevc = video
                    .as_ref()
                    .is_some_and(|annex| annex.codec == VideoCodec::H265);
                if frames == 1 {
                    info!(
                        kind,
                        bytes = frame.len(),
                        nal_types = ?nal_types(&frame, hevc),
                        start = %hex(&frame[..frame.len().min(32)]),
                        header = %shown_header,
                        "CarPlay: the screen's first frame"
                    );
                }
                let (Some(annex), Some(view)) = (&video, lent.as_mut()) else {
                    continue;
                };
                let Some((unit, keyframe)) = annex.access_unit(&frame) else {
                    unreadable += 1;
                    if unreadable == 1 {
                        warn!(kind, start = %hex(&frame[..frame.len().min(32)]), "CarPlay: a screen frame's NAL units do not hold");
                    }
                    continue;
                };
                if !keyed && !keyframe {
                    if !asked {
                        asked = true;
                        show.ask_keyframe(kind);
                    }
                    continue;
                }
                keyed = true;
                match view.push(&unit) {
                    PushResult::NeedKeyframe => show.ask_keyframe(kind),
                    PushResult::Stopped => {
                        warn!(
                            kind,
                            "CarPlay: the video decoder stopped; the screen is not shown"
                        );
                        lent = None;
                    }
                    PushResult::Accepted | PushResult::Dropped => {}
                }
            }
            Screen::Refused => {
                refused += 1;
                if refused == 1 {
                    warn!(kind, header = %shown_header, "CarPlay: a screen frame does not open");
                }
            }
            Screen::Other(opcode) => {
                others += 1;
                if others == 1 {
                    debug!(kind, opcode, header = %shown_header, "CarPlay: a screen message of another kind");
                }
            }
        }
        if logged.elapsed() >= TALLY_EVERY {
            debug!(
                kind,
                frames, bytes, refused, others, unreadable, "CarPlay: the screen stream so far"
            );
            logged = Instant::now();
        }
    }
    info!(
        kind,
        frames, bytes, refused, others, unreadable, "CarPlay: the screen stream's count"
    );
}

/// Counts the datagrams on one of an audio stream's ports until its stream
/// ends.
fn count_datagrams(socket: &UdpSocket, kind: i128, part: &str, on: &AtomicBool) {
    let mut buffer = vec![0u8; 64 * 1024];
    let (mut datagrams, mut bytes) = (0u64, 0u64);
    let mut logged = Instant::now();
    while on.load(Ordering::Relaxed) {
        match socket.recv_from(&mut buffer) {
            Ok((length, from)) => {
                datagrams += 1;
                bytes += length as u64;
                if datagrams == 1 {
                    info!(
                        kind,
                        part,
                        %from,
                        length,
                        start = %hex(&buffer[..length.min(32)]),
                        "CarPlay: the first audio datagram"
                    );
                }
            }
            Err(e) if timed_out(&e) => {}
            Err(e) => {
                warn!(%e, kind, part, "CarPlay: audio ended");
                break;
            }
        }
        if datagrams > 0 && logged.elapsed() >= TALLY_EVERY {
            debug!(kind, part, datagrams, bytes, "CarPlay: audio so far");
            logged = Instant::now();
        }
    }
    info!(
        kind,
        part, datagrams, bytes, "CarPlay: the audio stream's count"
    );
}
