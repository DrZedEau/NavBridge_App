//! The car's CarPlay receiver on the hotspot: the TCP port CarPlayStartSession
//! gives the iPhone, announced over mDNS as an AirPlay receiver on the
//! hotspot's interface. The iPhone's requests are RTSP's shape: a request
//! line, headers, then a body as long as Content-Length says. The receiver
//! answers pair-setup and pair-verify (`pairing`); after pair-verify the
//! connection is encrypted (`channel`), and the session's requests are
//! answered (`session`), with its other sockets in `streams`.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use super::audio::Devices;
use super::bplist;
use super::channel::{Opener, Sealer};
use super::iap2::accessory::Restart;
use super::keys::{hex, LongTermKey};
use super::pairing::{ChannelKeys, PairSetup, PairVerify, Progress};
use super::session::{Display, Session, PLIST_TYPE};
use super::streams::Streams;
use super::CarPlayConfig;
use crate::services::android_auto::ProjectionScreen;
use navbridge_common::{VideoCodec, MEDIA_DPI};
use tracing::{debug, info, warn};
use zbus::blocking::Connection;
use zbus::zvariant::OwnedObjectPath;

/// The receiver's TCP port: AirPlay's.
pub const PORT: u16 = 7000;

/// The version the receiver gives, in CarPlayStartSession and mDNS.
pub const SOURCE_VERSION: &str = "320.17";

/// The mDNS service CarPlay receivers announce.
const SERVICE: &str = "_airplay._tcp";

/// The features a CarPlay receiver announces, as LIVI gives them: mDNS
/// writes them as 0x44540380,0x61, the low 32 bits then the high.
pub const FEATURE_BITS: u64 = 0x61_4454_0380;

/// A request's headers, at most.
const MAX_HEAD: usize = 16 * 1024;
/// A request's body, at most.
const MAX_BODY: usize = 1024 * 1024;
/// An encrypted request's body, as much as the log shows in hex.
const LOGGED_BODY: usize = 4096;

/// Who the receiver is: what mDNS says of it, and GET /info.
#[derive(Clone)]
pub struct Announcement {
    /// The car's name, as NavBridge-984B.
    pub name: String,
    /// The hotspot's interface, as wlan0.
    pub interface: String,
    /// The hotspot's MAC address, as 88:A2:9E:53:85:17.
    pub device_id: String,
    /// The long-term public key, in hex.
    pub public_key: String,
    pub pairing_id: String,
    /// The Bluetooth adapter's address, as 88:A2:9E:53:85:18.
    pub bluetooth: Option<String>,
}

impl Announcement {
    /// The TXT record's entries.
    pub fn txt(&self) -> Vec<String> {
        let features = format!(
            "0x{:X},0x{:X}",
            FEATURE_BITS & 0xFFFF_FFFF,
            FEATURE_BITS >> 32
        );
        vec![
            format!("deviceid={}", self.device_id),
            format!("features={features}"),
            "flags=0x4".into(),
            "model=NavBridge".into(),
            format!("srcvers={SOURCE_VERSION}"),
            "protovers=1.1".into(),
            format!("pi={}", self.pairing_id),
            format!("pk={}", self.public_key),
        ]
    }
}

/// How long an iPhone may stay silent on its encrypted connection: it asks
/// POST /feedback every 2 s while its session lasts.
pub const SILENCE: Duration = Duration::from_secs(10);

/// How long an iPhone may stay silent before pair-verify, which it
/// otherwise does at once: a connection it left there would hold back the
/// next start.
pub const PAIRING_SILENCE: Duration = Duration::from_secs(60);

pub struct Receiver {
    pub port: u16,
    /// Closing this socket wakes the accept thread even on an idle hotspot.
    stop: UnixStream,
    worker: Option<thread::JoinHandle<()>>,
    /// Holds the mDNS record: avahi drops it once the connection closes.
    announced: Option<Connection>,
    context: Arc<Context>,
}

/// The connections to the receiver, by peer, while they last.
#[derive(Default)]
pub struct Connections(Mutex<Vec<Open>>);

struct Open {
    peer: SocketAddr,
    stream: TcpStream,
    device: Arc<str>,
}

impl Connections {
    pub fn add(&self, peer: SocketAddr, stream: &TcpStream, device: Arc<str>) -> io::Result<()> {
        self.0.lock().unwrap().push(Open {
            peer,
            stream: stream.try_clone()?,
            device,
        });
        Ok(())
    }

    pub fn remove(&self, peer: SocketAddr) {
        self.0.lock().unwrap().retain(|open| open.peer != peer);
    }

    /// How many are open.
    pub fn count(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    /// Shuts each down, so that its session ends; returns how many.
    pub fn end(&self) -> usize {
        self.end_matching(|_| true)
    }

    fn end_matching(&self, matches: impl Fn(&str) -> bool) -> usize {
        let mut open = self.0.lock().unwrap();
        let before = open.len();
        open.retain(|connection| {
            if matches(&connection.device) {
                let _ = connection.stream.shutdown(Shutdown::Both);
                return false;
            }
            true
        });
        before - open.len()
    }
}

/// The Bluetooth link that sent this phone to the receiver.
struct Expected {
    device: Arc<str>,
    restart: Restart,
}

impl Drop for Expected {
    fn drop(&mut self) {
        self.restart.cancel();
    }
}

/// What each connection to the receiver needs.
struct Context {
    /// The long-term key iPhones pair with.
    car: Arc<LongTermKey>,
    /// The Bluetooth device sent here by CarPlayStartSession. A new Arc
    /// distinguishes a fresh start even if the same phone pairs again.
    started: Mutex<Option<Expected>>,
    /// Who the receiver is, for GET /info's answer.
    announcement: Announcement,
    /// Where the MFi coprocessor is, for auth-setup.
    mfi: CarPlayConfig,
    /// Where the iPhone's screen shows.
    screen: Option<ProjectionScreen>,
    /// ALSA's devices for the iPhone's sound and the car's microphone.
    sound: Option<Devices>,
    connections: Connections,
}

impl Receiver {
    /// Listens on [`PORT`], over IPv6 and IPv4, and announces it. iPhones
    /// pair with `car`'s key; auth-setup asks the coprocessor `mfi` finds.
    /// The iPhone's screen shows in `screen`; its sound plays, and the car's
    /// microphone is captured, on ALSA's `sound` devices.
    pub fn start(
        announcement: &Announcement,
        car: Arc<LongTermKey>,
        mfi: CarPlayConfig,
        screen: Option<ProjectionScreen>,
        sound: Option<Devices>,
    ) -> Result<Self, String> {
        let listener = TcpListener::bind((Ipv6Addr::UNSPECIFIED, PORT))
            .or_else(|_| TcpListener::bind((Ipv4Addr::UNSPECIFIED, PORT)))
            .map_err(|e| format!("listen on port {PORT}: {e}"))?;
        let context = Context {
            car,
            started: Mutex::default(),
            announcement: announcement.clone(),
            mfi,
            screen,
            sound,
            connections: Connections::default(),
        };
        let mut receiver = Self::listen(listener, context).map_err(|e| e.to_string())?;
        receiver.announced = match announce(announcement) {
            Ok(connection) => Some(connection),
            Err(e) => {
                warn!(%e, "CarPlay: the receiver is not announced over mDNS");
                None
            }
        };
        info!(
            port = PORT,
            announced = receiver.announced.is_some(),
            "CarPlay: the receiver listens on the hotspot"
        );
        Ok(receiver)
    }

    fn listen(listener: TcpListener, context: Context) -> io::Result<Self> {
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        let (stop, wake) = UnixStream::pair()?;
        let context = Arc::new(context);
        let accepting = context.clone();
        let worker = thread::Builder::new()
            .name("carplay-receiver".into())
            .spawn(move || accept(listener, wake, accepting))?;
        Ok(Self {
            port,
            stop,
            worker: Some(worker),
            announced: None,
            context,
        })
    }

    pub(super) fn expect_phone(&self, device: &str, restart: &Restart) {
        let mut started = self.context.started.lock().unwrap();
        let device = match started.as_ref() {
            Some(current) if current.device.as_ref() == device => current.device.clone(),
            _ => device.into(),
        };
        *started = Some(Expected {
            device,
            restart: restart.clone(),
        });
    }

    /// Keep the sockets registered through teardown. The iAP2 controller
    /// can send its next start only after follow() has dropped the streams.
    pub(super) fn restart_session(&self) {
        let started = self.context.started.lock().unwrap();
        let Some(current) = started.as_ref() else {
            return;
        };
        let open = self.context.connections.0.lock().unwrap();
        for connection in open
            .iter()
            .filter(|c| Arc::ptr_eq(&c.device, &current.device))
        {
            current.restart.request();
            let _ = connection.stream.shutdown(Shutdown::Both);
        }
    }

    pub(super) fn end_session_of(&self, device: &str) -> bool {
        let mut started = self.context.started.lock().unwrap();
        let current = started
            .as_ref()
            .is_some_and(|s| s.device.as_ref() == device);
        if current {
            *started = None;
        }
        let closed = self
            .context
            .connections
            .end_matching(|owner| owner == device);
        current || closed > 0
    }

    /// How many iPhones' connections are open now.
    pub fn connected(&self) -> usize {
        self.context.connections.count()
    }

    /// Ends the sessions of the iPhones connected now.
    pub fn end_sessions(&self) {
        let started = self.context.started.lock().unwrap();
        if let Some(current) = started.as_ref() {
            current.restart.cancel();
        }
        let ended = self.context.connections.end();
        if ended > 0 {
            info!(
                connections = ended,
                "CarPlay: the receiver's connections ended"
            );
        }
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.context.started.lock().unwrap().take();
        let _ = self.stop.shutdown(Shutdown::Both);
        // Release the port before another receiver can start. No more
        // connections can be registered after the join.
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        self.end_sessions();
        info!(port = self.port, "CarPlay: the receiver stopped listening");
    }
}

fn accept(listener: TcpListener, wake: UnixStream, context: Arc<Context>) {
    let mut fds = [listener.as_raw_fd(), wake.as_raw_fd()].map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    loop {
        // SAFETY: both descriptors stay open for the duration of the poll.
        if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            warn!(%e, "CarPlay: the receiver could not wait for a connection");
            return;
        }
        if fds[1].revents != 0 {
            return;
        }
        let started = context.started.lock().unwrap();
        let (stream, peer) = match listener.accept() {
            Ok(connection) => connection,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
            Err(e) => {
                warn!(%e, "CarPlay: the receiver could not take a connection");
                continue;
            }
        };
        let Some(current) = started.as_ref() else {
            continue;
        };
        let device = current.device.clone();
        if let Err(e) = context.connections.add(peer, &stream, device.clone()) {
            warn!(%e, %peer, "CarPlay: could not track a connection");
            continue;
        }
        // The phone may have reconnected on its own before the next iAP2 poll.
        current.restart.cancel();
        drop(started);
        info!(%peer, "CarPlay: connection to the receiver");
        let serving = context.clone();
        let spawned = thread::Builder::new()
            .name("carplay-connection".into())
            .spawn(move || {
                follow(stream, peer, &serving, &device);
                serving.connections.remove(peer);
            });
        if let Err(e) = spawned {
            context.connections.remove(peer);
            warn!(%e, "CarPlay: could not follow a connection to the receiver");
        }
    }
}

/// Answers pairing on the connection, then the session's requests once it
/// is encrypted, until it closes. Other requests before pair-verify are
/// logged, unanswered.
fn follow(stream: TcpStream, peer: SocketAddr, context: &Context, device: &Arc<str>) {
    let car = &context.car;
    let mut writer = match stream.try_clone() {
        Ok(writer) => writer,
        Err(e) => return warn!(%e, %peer, "CarPlay: the receiver cannot answer"),
    };
    if let Err(e) = stream.set_read_timeout(Some(PAIRING_SILENCE)) {
        warn!(%e, %peer, "CarPlay: pairing waits for the iPhone however long it is silent");
    }
    let mut reader = BufReader::new(stream);
    let (mut setup, mut verify) = (PairSetup::default(), PairVerify::default());
    // As the iPhone names itself in its requests.
    let mut phone = String::from("iPhone");
    loop {
        let request = match read_request(&mut reader) {
            Ok(Some(request)) => request,
            Ok(None) => return info!(%peer, "CarPlay: the connection to the receiver closed"),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return info!(
                    %peer,
                    seconds = PAIRING_SILENCE.as_secs(),
                    "CarPlay: the iPhone fell silent before pair-verify; its connection ends"
                );
            }
            Err(e) => return warn!(%e, %peer, "CarPlay: unreadable request to the receiver"),
        };
        info!(%peer, request = %request.describe(), "CarPlay: request to the receiver");
        if let Some(name) = request
            .header("X-Apple-Client-Name")
            .filter(|name| !name.is_empty())
        {
            phone = name.into();
        }
        // An old connection must never write a key after Forget or attach
        // its identifier to the next iPhone. Serialize only the pairing step
        // with end_session_of, never a socket read or write.
        let started = context.started.lock().unwrap();
        if !started
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(&active.device, device))
        {
            return;
        }
        let (answer, progress) = match (request.method.as_str(), request.path.as_str()) {
            ("POST", "/pair-setup") => setup.handle(&request.body, car, device),
            ("POST", "/pair-verify") => verify.handle(&request.body, car, device),
            _ => continue,
        };
        drop(started);
        let reply = response(&request, "200 OK", Some(PAIRING_TYPE), &answer);
        if let Err(e) = writer.write_all(&reply) {
            return warn!(%e, %peer, "CarPlay: the receiver could not answer");
        }
        if let Some(keys) = log_progress(peer, &request.path, progress) {
            if !reader.buffer().is_empty() {
                warn!(%peer, "CarPlay: plain bytes after pair-verify, dropped");
            }
            return follow_encrypted(reader.into_inner(), peer, &phone, keys, context);
        }
    }
}

/// Pairing's answers, TLV8.
const PAIRING_TYPE: &str = "application/octet-stream";

/// Logs a pairing step; returns the channel's keys once pair-verify is done.
fn log_progress(peer: SocketAddr, path: &str, progress: Progress) -> Option<ChannelKeys> {
    match progress {
        Progress::Step(state) => info!(%peer, path, state, "CarPlay: pairing step answered"),
        Progress::Paired(iphone) => {
            info!(%peer, %iphone, "CarPlay: pair-setup done: the iPhone is paired")
        }
        Progress::Verified { iphone, keys } => {
            info!(%peer, %iphone, "CarPlay: pair-verify done: the connection is encrypted");
            return Some(keys);
        }
        Progress::Refused(e) => warn!(%peer, path, %e, "CarPlay: pairing step refused"),
    }
    None
}

/// Answers the session's requests on the encrypted channel until it closes;
/// the session's streams end with it.
/// The columns the iPhone is to leave black on `screen`, half on each side:
/// 160 for a 4:3 UI; none without a projection.
fn screen_margin(screen: Option<&ProjectionScreen>) -> u32 {
    screen.map_or(0, ProjectionScreen::margin_width)
}

fn follow_encrypted(
    stream: TcpStream,
    peer: SocketAddr,
    phone: &str,
    keys: ChannelKeys,
    context: &Context,
) {
    let mut writer = match stream.try_clone() {
        Ok(writer) => writer,
        Err(e) => return warn!(%e, %peer, "CarPlay: the receiver cannot answer"),
    };
    // A silent iPhone has gone, as off the hotspot: its session ends.
    if let Err(e) = stream.set_read_timeout(Some(SILENCE)) {
        warn!(%e, %peer, "CarPlay: the session waits for the iPhone however long it is silent");
    }
    let mut sealer = Sealer::new(keys.write);
    // The last phone connected has the projection and the sound: an Android
    // Auto session that runs ends first.
    let _turn = context
        .screen
        .as_ref()
        .map(|screen| screen.carplay_turn(phone));
    // As for Android Auto: on a 4:3 panel, the iPhone draws in the middle of
    // its screen, between margins.
    let margin = screen_margin(context.screen.as_ref());
    if margin > 0 {
        info!(%peer, margin, "CarPlay: the iPhone draws between margins, in the 4:3 panel's shape");
    }
    let streams = Streams::new(
        peer,
        context.mfi.clone(),
        context.screen.clone(),
        margin,
        phone,
        context.sound.clone(),
    );
    let (dpi, codec) = context.screen.as_ref().map_or(
        (MEDIA_DPI, VideoCodec::H264),
        ProjectionScreen::video_preferences,
    );
    let mut session = Session::new(
        streams,
        context.announcement.clone(),
        Display { margin, dpi },
        codec,
        keys.shared,
    );
    let mut reader = BufReader::new(Opener::new(stream, keys.read));
    loop {
        let request = match read_request(&mut reader) {
            Ok(Some(request)) => request,
            Ok(None) => return info!(%peer, "CarPlay: the session's connection closed"),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return info!(
                    %peer,
                    seconds = SILENCE.as_secs(),
                    "CarPlay: the iPhone fell silent; its session ends"
                );
            }
            Err(e) => {
                return warn!(%e, %peer, "CarPlay: unreadable encrypted request to the receiver")
            }
        };
        // Its keep-alive, every 2 s, is not worth a line.
        if request.path.ends_with("/feedback") {
            debug!(%peer, "CarPlay: feedback from the iPhone");
        } else {
            info!(
                %peer,
                request = %request.describe(),
                body = %shown_body(&request),
                "CarPlay: encrypted request to the receiver"
            );
        }
        let reply = session.handle(&request);
        match &reply.error {
            Some(e) => warn!(%peer, status = reply.status, %e, "CarPlay: request refused"),
            None if request.path.ends_with("/feedback") => {}
            None => info!(%peer, status = reply.status, answer = %reply.body, "CarPlay: answered"),
        }
        let answer = response(
            &request,
            reply.status,
            reply.body.content_type(),
            &reply.body.bytes(),
        );
        let sent = sealer
            .seal(&answer)
            .map_err(io::Error::other)
            .and_then(|sealed| writer.write_all(&sealed));
        if let Err(e) = sent {
            return warn!(%e, %peer, "CarPlay: the receiver could not answer");
        }
    }
}

/// A request's body, for the log: a property list as text, else in hex up
/// to [`LOGGED_BODY`] bytes.
pub fn shown_body(request: &Request) -> String {
    let plist = request
        .header("Content-Type")
        .is_some_and(|kind| kind == PLIST_TYPE);
    if plist {
        if let Ok(value) = bplist::decode(&request.body) {
            return value.to_string();
        }
    }
    hex(&request.body[..request.body.len().min(LOGGED_BODY)])
}

/// The answer to `request`: its protocol and sequence number, `status`, and
/// `body`.
pub fn response(
    request: &Request,
    status: &str,
    content_type: Option<&str>,
    body: &[u8],
) -> Vec<u8> {
    let mut head = format!("{} {status}\r\n", request.protocol);
    if let Some(sequence) = request.header("CSeq") {
        head.push_str(&format!("CSeq: {sequence}\r\n"));
    }
    head.push_str(&format!("Server: AirTunes/{SOURCE_VERSION}\r\n"));
    if let Some(content_type) = content_type {
        head.push_str(&format!("Content-Type: {content_type}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    let mut bytes = head.into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub method: String,
    pub path: String,
    /// As RTSP/1.0 or HTTP/1.1. An answer to one of the car's requests has
    /// its protocol as its method, its status code as its path and its
    /// reason as its protocol.
    pub protocol: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    /// An answer to one of the car's requests, not a request.
    pub fn is_answer(&self) -> bool {
        self.method.starts_with("RTSP/") || self.method.starts_with("HTTP/")
    }

    /// A header's value, whatever the case of its name.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// As the log shows it: the request line, the headers, and the body's
    /// length with its first bytes.
    pub fn describe(&self) -> String {
        let mut text = format!("{} {} {}", self.method, self.path, self.protocol);
        for (name, value) in &self.headers {
            text.push_str(&format!("; {name}: {value}"));
        }
        if !self.body.is_empty() {
            let shown: String = self
                .body
                .iter()
                .take(32)
                .map(|b| format!("{b:02x}"))
                .collect();
            let more = if self.body.len() > 32 { "..." } else { "" };
            text.push_str(&format!("; body {} bytes: {shown}{more}", self.body.len()));
        }
        text
    }
}

/// The next request on a connection, or None once it closes between
/// requests.
pub fn read_request(reader: &mut impl BufRead) -> io::Result<Option<Request>> {
    let invalid = |what: String| io::Error::new(io::ErrorKind::InvalidData, what);
    let mut lines = Vec::new();
    let mut read = 0;
    loop {
        let mut line = Vec::new();
        let count = (&mut *reader)
            .take((MAX_HEAD + 1 - read) as u64)
            .read_until(b'\n', &mut line)?;
        if count == 0 {
            return match read {
                0 => Ok(None),
                _ => Err(invalid("closed within a request".into())),
            };
        }
        read += count;
        if read > MAX_HEAD {
            return Err(invalid(format!("headers longer than {MAX_HEAD} bytes")));
        }
        let text = String::from_utf8(line).map_err(|e| {
            let bytes: String = e
                .as_bytes()
                .iter()
                .take(32)
                .map(|b| format!("{b:02x}"))
                .collect();
            invalid(format!("not text: {bytes}"))
        })?;
        let text = text.trim_end_matches(['\r', '\n']).to_string();
        if text.is_empty() {
            if lines.is_empty() {
                continue;
            }
            break;
        }
        lines.push(text);
    }
    let line = &lines[0];
    // An answer's reason can have spaces: "RTSP/1.0 400 Bad Request".
    let answer = line.starts_with("RTSP/") || line.starts_with("HTTP/");
    let mut first = line.split_whitespace();
    let (Some(method), Some(path), Some(protocol)) = (first.next(), first.next(), first.next())
    else {
        return Err(invalid(format!("not a request line: {line:?}")));
    };
    let protocol = match first.next() {
        None => protocol.to_string(),
        Some(_) if answer => line.splitn(3, ' ').nth(2).unwrap_or(protocol).to_string(),
        Some(_) => return Err(invalid(format!("not a request line: {line:?}"))),
    };
    let headers: Vec<(String, String)> = lines[1..]
        .iter()
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
        .collect();
    let mut request = Request {
        method: method.into(),
        path: path.into(),
        protocol,
        headers,
        body: Vec::new(),
    };
    let length = match request.header("Content-Length") {
        Some(length) => length
            .parse::<usize>()
            .map_err(|_| invalid(format!("Content-Length {length:?}")))?,
        None => 0,
    };
    if length > MAX_BODY {
        return Err(invalid(format!("a body of {length} bytes")));
    }
    request.body = vec![0; length];
    reader.read_exact(&mut request.body)?;
    Ok(Some(request))
}

#[zbus::proxy(
    interface = "org.freedesktop.Avahi.Server",
    default_service = "org.freedesktop.Avahi",
    default_path = "/",
    gen_async = false,
    blocking_name = "AvahiServerProxyBlocking"
)]
trait AvahiServer {
    fn entry_group_new(&self) -> zbus::Result<OwnedObjectPath>;
}

#[zbus::proxy(
    interface = "org.freedesktop.Avahi.EntryGroup",
    default_service = "org.freedesktop.Avahi",
    gen_async = false,
    blocking_name = "EntryGroupProxyBlocking"
)]
trait EntryGroup {
    #[allow(clippy::too_many_arguments)]
    fn add_service(
        &self,
        interface: i32,
        protocol: i32,
        flags: u32,
        name: &str,
        kind: &str,
        domain: &str,
        host: &str,
        port: u16,
        txt: Vec<Vec<u8>>,
    ) -> zbus::Result<()>;
    fn commit(&self) -> zbus::Result<()>;
}

/// avahi's "any interface" and "IPv4 and IPv6".
const AVAHI_UNSPECIFIED: i32 = -1;

/// Announces the receiver over mDNS on the hotspot's interface, through
/// avahi; the record lasts as long as the connection returned.
fn announce(announcement: &Announcement) -> zbus::Result<Connection> {
    let connection = Connection::system()?;
    let group = AvahiServerProxyBlocking::new(&connection)?.entry_group_new()?;
    let group = EntryGroupProxyBlocking::builder(&connection)
        .path(group)?
        .build()?;
    let interface = interface_index(&announcement.interface).unwrap_or(AVAHI_UNSPECIFIED);
    let txt = announcement
        .txt()
        .into_iter()
        .map(String::into_bytes)
        .collect();
    group.add_service(
        interface,
        AVAHI_UNSPECIFIED,
        0,
        &announcement.name,
        SERVICE,
        "",
        "",
        PORT,
        txt,
    )?;
    group.commit()?;
    Ok(connection)
}

/// The kernel's index of the interface `name`, as wlan0's.
fn interface_index(name: &str) -> Option<i32> {
    let name = std::ffi::CString::new(name).ok()?;
    // SAFETY: a NUL-terminated name that outlives the call.
    let index = unsafe { libc::if_nametoindex(name.as_ptr()) };
    i32::try_from(index).ok().filter(|index| *index != 0)
}

/// Exercise the real accept loop without advertising a test receiver.
#[cfg(test)]
pub(super) fn test_receiver(
    accessory: &super::Accessory,
    listener: TcpListener,
) -> Result<Receiver, String> {
    let car = accessory.key.as_ref().unwrap().clone();
    let context = Context {
        announcement: Announcement {
            name: accessory.identity.name.clone(),
            interface: "lo".into(),
            device_id: "00:00:00:00:00:00".into(),
            public_key: car.public_hex(),
            pairing_id: car.pairing_id.clone(),
            bluetooth: None,
        },
        car,
        started: Mutex::default(),
        mfi: accessory.config.clone(),
        screen: None,
        sound: None,
        connections: Connections::default(),
    };
    Receiver::listen(listener, context).map_err(|e| e.to_string())
}
