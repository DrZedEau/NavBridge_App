//! The car's I-Bus, through the carrier board's microcontroller, which
//! decodes the bus and tells NavBridge what happens there, by name, on its USB
//! serial port, in the protocol that protocol.rs reads.
//!
//! At each opening of the port, NavBridge says "HELLO 1". The board replies
//! with what its firmware has, then sends each reading as it is now, and each
//! change from then on. NavBridge then tells it again what it wants for the
//! session, which the board forgets when the port closes: "PDC ON" while the
//! reverse view is the PDC, so that the board asks the PDC for its distances
//! while the car is in reverse, and "MENU ON", as NavBridge fills the CD
//! changer menu's values. With settings.toml's auto_switch on, the first time
//! after the core starts, it asks for NavBridge's picture: "RGB RPI". When a
//! phone asks for the car's own screen, it asks for the navigation's: "RGB
//! NAV". Asked to set the car's clock, it sends the Pi's local date and time, "TIME
//! 2026-11-26 19:45:30", which the board puts on the car's I-Bus at the next
//! minute.
//!
//! A firmware from before protocol 1 does not know "HELLO": NavBridge then
//! says that the board's firmware is too old, and reads nothing from it.
//!
//! The car's buttons become UI inputs, as from keys. The board sends them
//! only while the display shows NavBridge's picture: while it shows the
//! factory navigation's, they are for the navigation and the radio. The
//! readings count whatever the picture, among them the ignition going off,
//! after which the Pi shuts down.
mod protocol;
mod serial;
#[cfg(test)]
mod tests;

use crate::config::IbusConfig;
use crate::services::events::{self, EventReceiver, EventSender};
use navbridge_common::{Ignition, InputAction, Picture, VehicleSnapshot};
pub use protocol::Button;
use protocol::{Caps, ClockResult, Event, Hello, Line, Phase, Press, PROTOCOL};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    io,
    os::fd::BorrowedFd,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tracing::{debug, info, warn};

/// How often an interface that is missing or went away is opened again.
const RETRY: Duration = Duration::from_secs(2);
/// The longest the thread waits for bytes before checking whether to stop.
const READ_WAIT: Duration = Duration::from_millis(500);
/// A longer line is not one of the board's, whose longest, "OK STATUS", is
/// about 700 bytes.
const MAX_LINE: usize = 1024;
/// The most characters a CD changer menu value has.
const MENU_VALUE_MAX: usize = 14;
/// The CD changer menu's key for the size of the phone's interface, and its
/// name in a firmware from before it.
const UI_SIZE: &str = "UI_SIZE";
const OLD_UI_SIZE: &str = "DPI";
/// The status while the board has not replied to "HELLO".
const WAITING: &str = "Waiting for the board";
/// The status with a firmware from before protocol 1.
const TOO_OLD: &str = "MCU firmware too old";

/// A car button's action for the UI, as a key's: pressed, then released.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ButtonInput {
    pub action: InputAction,
    pub pressed: bool,
}

/// What the CD changer menu, which the board draws on the factory screen,
/// asks of NavBridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuRequest {
    /// NavBridge was chosen in the menu: the display shows its picture.
    Open,
    /// The menu shows this section: send each of its values, with
    /// `IbusService::menu_value`.
    Get { section: String },
    /// A choice made in the menu: apply it, then send the value as it is.
    Set { key: String, value: String },
}

/// What the I-Bus thread passes to the main loop.
enum Report {
    Input(ButtonInput),
    Menu(MenuRequest),
    /// A reading changed.
    Changed,
}

/// What the main loop gets from the bus since it last looked.
#[derive(Debug, Default, PartialEq)]
pub struct Heard {
    /// The car's buttons, for the UI.
    pub inputs: Vec<ButtonInput>,
    /// The CD changer menu's requests, in order.
    pub menu: Vec<MenuRequest>,
    /// A reading changed: the UI should see it now, not at the next snapshot.
    pub changed: bool,
}

/// What the main loop asks of the I-Bus thread.
#[derive(Debug)]
enum Request {
    /// Whether the reverse view is the PDC.
    Pdc(bool),
    /// Set the car's clock to the Pi's local time, as it is when it goes.
    Clock,
    /// A CD changer menu value.
    MenuValue { key: String, value: String },
    /// The factory navigation's picture.
    Navigation,
    /// The microcontroller's bootloader, for new firmware.
    Bootloader,
}

/// The board whose bootloader takes firmware over USB, in its reply to
/// "HELLO".
const UPDATED_BOARD: &str = "cm4";

pub struct IbusService {
    state: Arc<Mutex<State>>,
    reports: EventReceiver<Report>,
    /// To the I-Bus thread, while there is one.
    requests: Option<EventSender<Request>>,
    /// How long after the ignition goes off the Pi shuts down, if it does.
    shutdown_delay: Option<Duration>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl IbusService {
    pub fn start(config: IbusConfig) -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let (reports_sender, reports) = events::channel().expect("create the I-Bus event channel");
        let shutdown_delay = config
            .shutdown
            .then(|| Duration::from_secs(config.shutdown_delay_s));
        state.lock().unwrap().shutdown_delay = shutdown_delay;
        let (requests, worker) = if config.enabled {
            state.lock().unwrap().problem = Some("Opening the interface".into());
            let (sender, receiver) = events::channel().expect("create the I-Bus request channel");
            let mut link = Link {
                device: PathBuf::from(config.device),
                state: state.clone(),
                stop: stop.clone(),
                requests: receiver,
                reports: reports_sender,
                bindings: config.buttons,
                pdc: false,
                auto_switch: config.auto_switch,
                skipped: HashSet::new(),
            };
            let worker = thread::Builder::new()
                .name("ibus".into())
                .spawn(move || run(&mut link))
                .expect("start the I-Bus thread");
            (Some(sender), Some(worker))
        } else {
            state.lock().unwrap().problem = Some("Off in core.toml".into());
            (None, None)
        };
        Self {
            state,
            reports,
            requests,
            shutdown_delay,
            stop,
            worker,
        }
    }

    fn request(&self, request: Request) {
        if let Some(requests) = &self.requests {
            let _ = requests.send(request);
        }
    }

    /// Whether the board asks the PDC for its distances while the car is in
    /// reverse: while the reverse view is the PDC. The board is told, "PDC ON" or
    /// "PDC OFF", at once, and again at each session.
    pub fn set_pdc(&self, on: bool) {
        self.request(Request::Pdc(on));
    }

    pub fn snapshot(&self) -> VehicleSnapshot {
        self.state.lock().unwrap().snapshot()
    }

    /// Asks the board to set the car's clock to the Pi's local time, which
    /// it reads when it sends the command, at once. Returns false, asking
    /// nothing, while the board is not connected or its firmware cannot.
    pub fn set_car_clock(&self) -> bool {
        let able = {
            let state = self.state.lock().unwrap();
            state.problem.is_none() && state.caps.clock
        };
        if able {
            self.request(Request::Clock);
        }
        able
    }

    /// Sends a value the CD changer menu asked for, as it shows it: 1 to 14
    /// characters, "-" for none.
    pub fn menu_value(&self, key: &str, value: &str) {
        self.request(Request::MenuValue {
            key: key.into(),
            value: menu_text(value),
        });
    }

    /// Asks the board for the factory navigation's picture, "RGB NAV", as for
    /// a phone that asks for the car's own screen.
    pub fn show_navigation(&self) {
        self.request(Request::Navigation);
    }

    /// Has a NavBridge CM4's microcontroller start its bootloader: its port
    /// goes away, and a new session starts with the new firmware.
    pub fn start_bootloader(&self) {
        self.request(Request::Bootloader);
    }

    /// The ignition has been off for the shutdown delay, and stayed off: time
    /// for the Pi to shut down.
    pub fn shutdown_due(&self) -> bool {
        let Some(delay) = self.shutdown_delay else {
            return false;
        };
        self.state
            .lock()
            .unwrap()
            .ignition_off_at
            .is_some_and(|at| at.elapsed() >= delay)
    }

    /// The car's buttons, the CD changer menu's requests, and whether a
    /// reading changed, since the last call.
    pub fn take(&self) -> Heard {
        let mut heard = Heard::default();
        for report in self.reports.take() {
            match report {
                Report::Input(input) => heard.inputs.push(input),
                Report::Menu(request) => heard.menu.push(request),
                Report::Changed => heard.changed = true,
            }
        }
        heard
    }

    /// Readable whenever `take` has something to return.
    pub fn event_fd(&self) -> BorrowedFd<'_> {
        self.reports.fd()
    }
}

impl Drop for IbusService {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Wakes the thread from its wait for the board.
        drop(self.requests.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// A menu value as the board takes it: printable ASCII, at most 14
/// characters, and "-" rather than none.
fn menu_text(value: &str) -> String {
    let text: String = value
        .chars()
        .filter(|c| (' '..='~').contains(c))
        .take(MENU_VALUE_MAX)
        .collect();
    match text.trim() {
        "" => "-".into(),
        text => text.into(),
    }
}

/// What the I-Bus thread works with.
struct Link {
    device: PathBuf,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    requests: EventReceiver<Request>,
    reports: EventSender<Report>,
    bindings: BTreeMap<Button, InputAction>,
    /// The reverse view is the PDC.
    pdc: bool,
    /// settings.toml's auto_switch, until the board has been asked once for
    /// NavBridge's picture.
    auto_switch: bool,
    /// The events NavBridge does not use, each logged once.
    skipped: HashSet<String>,
}

impl Link {
    fn report(&self, report: Report) {
        let _ = self.reports.send(report);
    }
}

/// Keeps the interface open, opening it again whenever it is missing or goes
/// away, until the core stops.
fn run(link: &mut Link) {
    let mut reported: Option<String> = None;
    while !link.stop.load(Ordering::Relaxed) {
        let problem = match serial::Port::open(&link.device) {
            Ok(mut port) => {
                info!(device = %link.device.display(), "the board's port is open");
                link.state.lock().unwrap().opened();
                let Some(e) = listen(&mut port, link) else {
                    return;
                };
                warn!(%e, "I-Bus interface lost");
                "Interface lost".to_string()
            }
            Err(e) => {
                let problem = unavailable(&e);
                // Once, not at every retry.
                if reported.as_deref() != Some(problem.as_str()) {
                    info!(%e, device = %link.device.display(), "I-Bus interface unavailable");
                }
                problem
            }
        };
        reported = Some(problem.clone());
        link.state.lock().unwrap().closed(problem);
        let retry_at = Instant::now() + RETRY;
        while Instant::now() < retry_at && !link.stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(100));
        }
    }
}

fn unavailable(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::NotFound => "Interface not connected".into(),
        io::ErrorKind::PermissionDenied => "No permission to read the interface".into(),
        _ => format!("Interface unavailable: {e}"),
    }
}

/// One opening of the board's port, which is one session for the board.
#[derive(Default)]
struct Session {
    /// The commands sent, oldest first, each until its reply.
    sent: VecDeque<String>,
    /// What the firmware has, from its reply to "HELLO"; `None` until then,
    /// and with a firmware that does not speak protocol 1.
    caps: Option<Caps>,
    /// "PDC ON" was sent, this session.
    pdc: bool,
    /// A line that is not protocol 1's was logged.
    foreign: bool,
    /// The firmware is from before UI_SIZE, and calls it DPI.
    dpi_key: bool,
    /// The menu's keys whose refusal was logged: one the firmware is from
    /// before, such as THEME, is refused every 2 seconds while its page shows.
    refused: HashSet<String>,
}

impl Session {
    fn send(&mut self, port: &mut serial::Port, command: String) -> io::Result<()> {
        debug!(%command, "to the board");
        port.send(&command)?;
        self.sent.push_back(command);
        Ok(())
    }

    /// Tells the board whether to ask the PDC, if the firmware can and it
    /// was told otherwise.
    fn tell_pdc(&mut self, port: &mut serial::Port, on: bool) -> io::Result<()> {
        if self.caps.is_some_and(|caps| caps.pdc) && self.pdc != on {
            self.pdc = on;
            self.send(port, if on { "PDC ON" } else { "PDC OFF" }.into())?;
        }
        Ok(())
    }

    /// The command a reply is for: the oldest still waiting.
    fn replied(&mut self, line: &str) -> Option<String> {
        let command = self.sent.pop_front();
        if command.is_none() {
            debug!(line, "a reply to no command");
        }
        command
    }
}

/// Talks with the board until the interface goes away, which returns why, or
/// the core stops, and does what the main loop asks.
fn listen(port: &mut serial::Port, link: &mut Link) -> Option<io::Error> {
    let mut session = Session::default();
    let mut pending = Vec::new();
    let mut chunk = [0u8; 1024];
    // A line too long to be the board's is being dropped, up to its end.
    let mut overlong = false;
    // Asked while no session was open: only the PDC's choice still holds.
    for request in link.requests.take() {
        if let Request::Pdc(on) = request {
            link.pdc = on;
        }
    }
    if let Err(e) = session.send(port, format!("HELLO {PROTOCOL}")) {
        return Some(e);
    }
    while !link.stop.load(Ordering::Relaxed) {
        for request in link.requests.take() {
            if let Err(e) = requested(request, port, &mut session, link) {
                return Some(e);
            }
        }
        let n = match port.read(&mut chunk, READ_WAIT, link.requests.fd()) {
            Ok(n) => n,
            Err(e) => return Some(e),
        };
        pending.extend_from_slice(&chunk[..n]);
        while let Some(end) = pending.iter().position(|&byte| byte == b'\n') {
            let bytes: Vec<u8> = pending.drain(..=end).collect();
            if std::mem::take(&mut overlong) {
                continue;
            }
            if end > MAX_LINE {
                link.state.lock().unwrap().bad_lines += 1;
                continue;
            }
            let line = String::from_utf8_lossy(&bytes[..end]);
            if let Err(e) = received(&line, port, &mut session, link) {
                return Some(e);
            }
        }
        if pending.len() > MAX_LINE && !overlong {
            link.state.lock().unwrap().bad_lines += 1;
            overlong = true;
        }
        if overlong {
            pending.clear();
        }
    }
    None
}

/// Does what the main loop asked, if the board can.
fn requested(
    request: Request,
    port: &mut serial::Port,
    session: &mut Session,
    link: &mut Link,
) -> io::Result<()> {
    let caps = session.caps.unwrap_or_default();
    match request {
        Request::Pdc(on) => {
            link.pdc = on;
            session.tell_pdc(port, on)?;
        }
        // The time as it is now, not when the main loop asked.
        Request::Clock if caps.clock => {
            let command = clock_command(&navbridge_common::local_time());
            info!(%command, "asking the board to set the car's clock");
            session.send(port, command)?;
        }
        Request::MenuValue { key, value } if caps.menu => {
            let key = match key.as_str() {
                UI_SIZE if session.dpi_key => OLD_UI_SIZE,
                key => key,
            };
            session.send(port, format!("MENU VALUE {key} {value}"))?;
        }
        Request::Navigation => {
            info!("asking the board for the navigation's picture");
            session.send(port, "RGB NAV".into())?;
        }
        Request::Bootloader if link.state.lock().unwrap().firmware.is_some() => {
            info!("the board starts its bootloader, for new firmware");
            // A firmware starts on the navigation's picture: NavBridge's comes
            // back with the new one, if it is what the display shows.
            link.auto_switch |= link.state.lock().unwrap().car.picture == Some(Picture::Pi);
            session.send(port, "DFU".into())?;
        }
        // The session it was for has ended.
        request => debug!(?request, "not sent: the board cannot take it now"),
    }
    Ok(())
}

/// A line from the board.
fn received(
    line: &str,
    port: &mut serial::Port,
    session: &mut Session,
    link: &mut Link,
) -> io::Result<()> {
    match protocol::parse(line) {
        Line::Ok { command, fields } => {
            let Some(sent) = session.replied(line) else {
                return Ok(());
            };
            if !command.eq_ignore_ascii_case(first_word(&sent)) {
                warn!(%sent, reply = line, "the board's reply is not for the command sent");
                return Ok(());
            }
            match first_word(&sent) {
                "HELLO" => {
                    let hello = Hello::new(&fields);
                    if hello.protocol == Some(PROTOCOL) {
                        return connected(&hello, port, session, link);
                    }
                    warn!(reply = line, "the board's firmware speaks another protocol");
                    let speaks = fields.get("proto").unwrap_or("?");
                    link.state.lock().unwrap().problem =
                        Some(format!("MCU firmware speaks protocol {speaks}"));
                }
                "TIME" => info!(
                    at = fields.get("at").unwrap_or("?"),
                    wait_s = fields.get("wait").unwrap_or("?"),
                    "the board sets the car's clock at the next minute"
                ),
                "PDC" => info!(
                    state = fields.get("state").unwrap_or("?"),
                    "told the board whether to ask the PDC in reverse"
                ),
                "RGB" => info!(
                    source = fields.get("source").unwrap_or("?"),
                    "the board switched the picture"
                ),
                "MENU" => {
                    if let Some(state) = fields.get("state") {
                        info!(state, "the CD changer menu's values are NavBridge's");
                    }
                }
                _ => debug!(%sent, reply = line, "the board replied"),
            }
        }
        Line::Err {
            command, fields, ..
        } => {
            let Some(sent) = session.replied(line) else {
                return Ok(());
            };
            // A firmware from before UI_SIZE: the same value, by its old key.
            match menu_value_sent(&sent) {
                Some((UI_SIZE, value)) if !session.dpi_key => {
                    info!("the board's firmware calls UI_SIZE by its old name, DPI");
                    session.dpi_key = true;
                    return session.send(port, format!("MENU VALUE {OLD_UI_SIZE} {value}"));
                }
                // Refused for another reason, then: back to the new key.
                Some((OLD_UI_SIZE, _)) => session.dpi_key = false,
                _ => {}
            }
            if menu_value_sent(&sent).is_some_and(|(key, _)| !session.refused.insert(key.into())) {
                debug!(%sent, reply = line, "the board refused a menu value again");
                return Ok(());
            }
            warn!(%sent, reply = line, "the board did not do a command");
            if first_word(&sent) == "HELLO" && command.eq_ignore_ascii_case("HELLO") {
                let speaks = fields.get("proto").unwrap_or("?");
                link.state.lock().unwrap().problem =
                    Some(format!("MCU firmware speaks protocol {speaks}"));
            }
        }
        Line::Event { topic, fields } => {
            link.state.lock().unwrap().events += 1;
            match protocol::event(topic, &fields) {
                Some(event) => happened(event, link),
                // Each once, to find out what else the board sends.
                None => {
                    if link.skipped.insert(topic.to_owned()) {
                        debug!(line, "an event NavBridge does not use");
                    }
                }
            }
        }
        Line::Debug => {}
        // A firmware from before protocol 1: its reply to "HELLO".
        Line::Other(text) if text.starts_with("ERROR") && !session.sent.is_empty() => {
            if session.replied(line).as_deref().map(first_word) == Some("HELLO") {
                warn!(
                    reply = line,
                    "the board's firmware is from before protocol 1: update it, with DFU"
                );
                link.state.lock().unwrap().problem = Some(TOO_OLD.into());
            }
        }
        // Such as a firmware from before protocol 1's frames.
        Line::Other(_) => {
            if !std::mem::replace(&mut session.foreign, true) {
                debug!(line, "a line that is not protocol 1's");
            }
        }
    }
    Ok(())
}

/// The key and value of a "MENU VALUE" command.
fn menu_value_sent(command: &str) -> Option<(&str, &str)> {
    command.strip_prefix("MENU VALUE ")?.split_once(' ')
}

fn first_word(command: &str) -> &str {
    command.split(' ').next().unwrap_or_default()
}

/// The board speaks protocol 1: what NavBridge wants for this session, which
/// starts with none of it.
fn connected(
    hello: &Hello,
    port: &mut serial::Port,
    session: &mut Session,
    link: &mut Link,
) -> io::Result<()> {
    info!(
        firmware = hello.firmware.unwrap_or("?"),
        board = hello.board.unwrap_or("?"),
        caps = ?hello.caps,
        "the board's microcontroller speaks protocol 1"
    );
    session.caps = Some(hello.caps);
    session.pdc = false;
    link.state.lock().unwrap().connected(hello);
    session.tell_pdc(port, link.pdc)?;
    if hello.caps.menu {
        session.send(port, "MENU ON".into())?;
    }
    // Once: later sessions leave the picture as it is.
    if std::mem::take(&mut link.auto_switch) {
        info!("asking the board for NavBridge's picture");
        session.send(port, "RGB RPI".into())?;
    }
    Ok(())
}

/// What the board says happened in the car.
fn happened(event: Event, link: &mut Link) {
    match event {
        Event::Button(press) => {
            debug!(?press, "I-Bus button");
            for input in inputs(press, &link.bindings) {
                link.report(Report::Input(input));
            }
        }
        Event::Clock { result, at } => {
            let at = at.as_deref().unwrap_or("?");
            match result {
                Some(ClockResult::Sent) => info!(at, "the car's clock was set"),
                _ => warn!(
                    at,
                    "the board's I-Bus queue was full: the car's clock was not set"
                ),
            }
        }
        Event::MenuOpen => link.report(Report::Menu(MenuRequest::Open)),
        Event::MenuGet { section } => link.report(Report::Menu(MenuRequest::Get { section })),
        Event::MenuSet { key, value } => {
            let key = if key == OLD_UI_SIZE {
                UI_SIZE.into()
            } else {
                key
            };
            link.report(Report::Menu(MenuRequest::Set { key, value }));
        }
        reading => {
            if link.state.lock().unwrap().reading(&reading, Instant::now()) {
                debug!(?reading, "I-Bus reading");
                link.report(Report::Changed);
            }
        }
    }
}

/// The board's command that sets the car's clock: a local date and time, as
/// "TIME 2026-11-26 19:45:30", 24-hour. The seconds let the firmware wait for
/// the next minute, as the car's clock takes hours and minutes.
fn clock_command(time: &libc::tm) -> String {
    format!(
        "TIME {:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        time.tm_year + 1900,
        time.tm_mon + 1,
        time.tm_mday,
        time.tm_hour,
        time.tm_min,
        time.tm_sec
    )
}

/// The UI's inputs for a button: a tap, pressed and released at once, for a
/// press and for each detent of the knob. Buttons act on their press alone:
/// holding one, and letting it go, do nothing more. A button with no action
/// gives none.
fn inputs(press: Press, bindings: &BTreeMap<Button, InputAction>) -> Vec<ButtonInput> {
    let Some(&action) = bindings.get(&press.button) else {
        return Vec::new();
    };
    if press.phase != Phase::Press {
        return Vec::new();
    }
    (0..press.steps)
        .flat_map(|_| {
            [
                ButtonInput {
                    action,
                    pressed: true,
                },
                ButtonInput {
                    action,
                    pressed: false,
                },
            ]
        })
        .collect()
}

#[derive(Default)]
struct State {
    /// Why there is no session with the board; `None` while there is one.
    problem: Option<String>,
    /// What the board's firmware has, this session.
    caps: Caps,
    /// Its version, on a board that can be updated.
    firmware: Option<String>,
    /// The car, as the board last said: each reading holds until it says
    /// otherwise.
    car: VehicleSnapshot,
    /// When the board said the ignition went off, until it says otherwise;
    /// it outlasts the interface going away.
    ignition_off_at: Option<Instant>,
    shutdown_delay: Option<Duration>,
    events: u64,
    bad_lines: u64,
}

impl State {
    fn opened(&mut self) {
        self.problem = Some(WAITING.into());
    }

    fn connected(&mut self, hello: &Hello) {
        self.problem = None;
        self.caps = hello.caps;
        self.firmware = hello
            .firmware
            .filter(|_| hello.board == Some(UPDATED_BOARD))
            .map(Into::into);
    }

    /// Off starts the shutdown delay; any other position ends it.
    fn ignition_changed(&mut self, ignition: Ignition, now: Instant) {
        let off = ignition == Ignition::Off;
        if off && self.ignition_off_at.is_none() {
            self.ignition_off_at = Some(now);
            match self.shutdown_delay {
                Some(delay) if delay.is_zero() => info!("ignition off"),
                Some(delay) => info!(
                    seconds = delay.as_secs(),
                    "ignition off: the Pi shuts down unless it comes back on"
                ),
                None => {}
            }
        } else if !off && self.ignition_off_at.take().is_some() {
            info!(?ignition, "ignition back: no shutdown");
        }
    }

    /// Nothing the board said before holds any more; the counts stay.
    fn closed(&mut self, problem: String) {
        *self = Self {
            problem: Some(problem),
            events: self.events,
            bad_lines: self.bad_lines,
            ignition_off_at: self.ignition_off_at,
            shutdown_delay: self.shutdown_delay,
            ..Self::default()
        };
    }

    /// One of the board's state events, each with its whole topic. Returns
    /// whether a reading changed.
    fn reading(&mut self, event: &Event, now: Instant) -> bool {
        let before = self.car.clone();
        let car = &mut self.car;
        match *event {
            Event::Ignition(ignition) => {
                car.ignition = ignition;
                // Unknown, as before the cluster has said, changes nothing.
                if let Some(ignition) = ignition {
                    self.ignition_changed(ignition, now);
                }
            }
            Event::Speed { kmh, rpm } => (car.speed_kmh, car.rpm) = (kmh, rpm),
            Event::Temperatures { outside, coolant } => {
                (car.outside_c, car.coolant_c) = (outside, coolant)
            }
            Event::Obc {
                range_km,
                consumption_dl,
            } => (car.range_km, car.consumption_dl) = (range_km, consumption_dl),
            Event::Sensors { handbrake, reverse } => {
                if car.reverse != reverse {
                    info!(?reverse, "reverse gear");
                }
                (car.handbrake, car.reverse) = (handbrake, reverse);
            }
            Event::Lights { low_beam } => car.low_beam = low_beam,
            Event::Pdc { distances, .. } => car.pdc = distances,
            Event::Picture(picture) => {
                if car.picture != picture {
                    info!(?picture, "the display's picture");
                }
                car.picture = picture;
            }
            Event::Changer(changer) => {
                if car.changer != changer {
                    info!(?changer, "the board's CD changer emulator");
                }
                car.changer = changer;
            }
            _ => {}
        }
        self.car != before
    }

    fn snapshot(&self) -> VehicleSnapshot {
        let mut vehicle = match &self.problem {
            Some(problem) => VehicleSnapshot {
                status: problem.clone(),
                ..Default::default()
            },
            None => VehicleSnapshot {
                status: "Connected".into(),
                interface: true,
                firmware: self.firmware.clone(),
                ..self.car.clone()
            },
        };
        vehicle.events = self.events;
        vehicle.bad_lines = self.bad_lines;
        // With the ignition off, the engine is not running, whatever the
        // cluster last said.
        if matches!(vehicle.ignition, Some(Ignition::Off | Ignition::Accessory)) {
            (vehicle.speed_kmh, vehicle.rpm) = (None, None);
        }
        vehicle
    }
}
