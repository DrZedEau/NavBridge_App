//! The car's I-Bus, through the carrier board's microcontroller, which passes
//! on each frame it hears as a line on its USB serial port. The core sends no
//! frame towards the car itself; the board gets three commands. With Settings'
//! Automatic switch on, "RGB RPI", for NavBridge's picture, the first time its
//! port opens after the core starts. At Settings' Set car clock, the Pi's
//! local date and time, "TIME 2026-11-26 19:45:30", which the board's firmware
//! puts on the car's I-Bus for its clock. And with Settings' Reverse on PDC,
//! while the car is in reverse, "IBUS SEND 1 3F03601B47" four times a second:
//! the board puts that frame on the car's I-Bus, asking the PDC for its
//! distances, as BlueBus does, and its answer is read as any frame.
//!
//! The car's buttons become UI inputs, as from keys, but only while the board
//! says the display shows NavBridge's picture ("RGB RPI"). While it shows the
//! factory navigation's ("RGB NAV"), and until the board says which, the
//! buttons are for the navigation and the radio, and are dropped. Readings
//! count whatever the picture, among them the cluster's ignition-off, after
//! which the Pi shuts down.
mod frame;
mod serial;
#[cfg(test)]
mod tests;

use crate::config::IbusConfig;
use crate::services::events::{self, EventReceiver, EventSender};
pub use frame::Button;
use frame::{Phase, Picture, Press, Reading};
use navbridge_common::{Ignition, InputAction, PdcDistances, VehicleSnapshot};
use std::{
    collections::{BTreeMap, HashSet},
    io,
    os::fd::BorrowedFd,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tracing::{debug, info, warn};

/// Without a frame for this long, the bus is asleep or disconnected, and
/// nothing heard before is current.
const SILENCE: Duration = Duration::from_secs(10);
/// The cluster sends road and engine speed every 2 seconds with the ignition
/// on; older ones no longer describe the car.
const SPEED_EXPIRY: Duration = Duration::from_secs(10);
/// How often an interface that is missing or went away is opened again.
const RETRY: Duration = Duration::from_secs(2);
/// How often the PDC is asked for its distances while they are shown, as
/// BlueBus asks it.
const PDC_INTERVAL: Duration = Duration::from_millis(250);
/// The PDC's distances are current for this long after its answer.
const PDC_EXPIRY: Duration = Duration::from_secs(2);
/// The longest the thread waits for bytes before checking whether to stop.
const READ_WAIT: Duration = Duration::from_millis(500);
/// A longer line is not one of the board's.
const MAX_LINE: usize = 512;

/// A car button's action for the UI, as a key's: pressed, then released.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ButtonInput {
    pub action: InputAction,
    pub pressed: bool,
}

/// What the I-Bus thread passes to the main loop.
enum Event {
    Input(ButtonInput),
    /// A reading changed.
    Changed,
}

/// What the main loop gets from the bus since it last looked.
#[derive(Debug, Default, PartialEq)]
pub struct Heard {
    /// The car's buttons, for the UI.
    pub inputs: Vec<ButtonInput>,
    /// A reading changed: the UI should see it now, not at the next snapshot.
    pub changed: bool,
}

/// What the main loop asks of the I-Bus thread.
struct Flags {
    /// Set the car's clock, once.
    clock: Arc<AtomicBool>,
    /// Ask the PDC for its distances while in reverse.
    pdc: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

/// The car's buttons, and the channel to the main loop.
struct Buttons {
    bindings: BTreeMap<Button, InputAction>,
    events: EventSender<Event>,
}

pub struct IbusService {
    state: Arc<Mutex<State>>,
    events: EventReceiver<Event>,
    /// How long after the ignition goes off the Pi shuts down, if it does.
    shutdown_delay: Option<Duration>,
    /// Settings asked to set the car's clock, which the I-Bus thread does as
    /// soon as it can.
    clock: Arc<AtomicBool>,
    /// Settings' Reverse is PDC: in reverse, the PDC is asked for its
    /// distances.
    pdc: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl IbusService {
    pub fn start(config: IbusConfig) -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        let clock = Arc::new(AtomicBool::new(false));
        let pdc = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, events) = events::channel().expect("create the I-Bus event channel");
        let shutdown_delay = config
            .shutdown
            .then(|| Duration::from_secs(config.shutdown_delay_s));
        state.lock().unwrap().shutdown_delay = shutdown_delay;
        let worker = if config.enabled {
            state.lock().unwrap().problem = Some("Opening the interface".into());
            let shared = state.clone();
            let flags = Flags {
                clock: clock.clone(),
                pdc: pdc.clone(),
                stop: stop.clone(),
            };
            let device = PathBuf::from(config.device);
            let buttons = Buttons {
                bindings: config.buttons,
                events: sender,
            };
            let auto_switch = config.auto_switch;
            let worker = thread::Builder::new()
                .name("ibus".into())
                .spawn(move || run(&device, &shared, &flags, &buttons, auto_switch))
                .expect("start the I-Bus thread");
            Some(worker)
        } else {
            state.lock().unwrap().problem = Some("Off in core.toml".into());
            None
        };
        Self {
            state,
            events,
            shutdown_delay,
            clock,
            pdc,
            stop,
            worker,
        }
    }

    /// Whether the PDC is asked for its distances, four times a second while
    /// the car is in reverse: while Settings' Reverse is PDC.
    pub fn set_pdc(&self, on: bool) {
        self.pdc.store(on, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> VehicleSnapshot {
        self.state.lock().unwrap().snapshot(Instant::now())
    }

    /// Asks the board to set the car's clock to the Pi's local time, which
    /// it reads when it sends the command, within half a second. Returns
    /// false, asking nothing, while the board's port is not open.
    pub fn set_car_clock(&self) -> bool {
        let open = self.worker.is_some() && self.state.lock().unwrap().problem.is_none();
        if open {
            self.clock.store(true, Ordering::Relaxed);
        }
        open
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

    /// The car's buttons, and whether a reading changed, since the last call.
    pub fn take(&self) -> Heard {
        let mut heard = Heard::default();
        for event in self.events.take() {
            match event {
                Event::Input(input) => heard.inputs.push(input),
                Event::Changed => heard.changed = true,
            }
        }
        heard
    }

    /// Readable whenever `take` has something to return.
    pub fn event_fd(&self) -> BorrowedFd<'_> {
        self.events.fd()
    }
}

impl Drop for IbusService {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Keeps the interface open, opening it again whenever it is missing or goes
/// away, until the core stops. With `auto_switch`, the first time it opens,
/// asks the board for NavBridge's picture; later openings leave the picture
/// as it is. While it is open, does what `flags` ask: sets the car's clock,
/// and asks the PDC for its distances.
fn run(
    device: &Path,
    state: &Mutex<State>,
    flags: &Flags,
    buttons: &Buttons,
    mut auto_switch: bool,
) {
    let stop = &flags.stop;
    let mut reported: Option<String> = None;
    let mut undecoded = HashSet::new();
    while !stop.load(Ordering::Relaxed) {
        let problem = match serial::Port::open(device) {
            Ok(mut port) => {
                info!(device = %device.display(), "reading the I-Bus");
                // Only asked while it is open, as now.
                flags.clock.store(false, Ordering::Relaxed);
                state.lock().unwrap().opened();
                // The board replies with the picture's line, as at each change.
                if auto_switch {
                    match port.send("RGB RPI") {
                        Ok(()) => {
                            info!("asked the board for NavBridge's picture");
                            auto_switch = false;
                        }
                        // Again when the port opens next.
                        Err(e) => warn!(%e, "could not ask the board for NavBridge's picture"),
                    }
                }
                let Some(e) = listen(&mut port, state, flags, &mut undecoded, buttons) else {
                    return;
                };
                warn!(%e, "I-Bus interface lost");
                "Interface lost".to_string()
            }
            Err(e) => {
                let problem = unavailable(&e);
                // Once, not at every retry.
                if reported.as_deref() != Some(problem.as_str()) {
                    info!(%e, device = %device.display(), "I-Bus interface unavailable");
                }
                problem
            }
        };
        reported = Some(problem.clone());
        state.lock().unwrap().closed(problem);
        let retry_at = Instant::now() + RETRY;
        while Instant::now() < retry_at && !stop.load(Ordering::Relaxed) {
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

/// Reads lines until the interface goes away, which returns why, or the core
/// stops, and does what `flags` ask: sets the car's clock, and in reverse
/// asks the PDC for its distances through the board, which puts the question
/// on the car's I-Bus.
fn listen(
    port: &mut serial::Port,
    state: &Mutex<State>,
    flags: &Flags,
    undecoded: &mut HashSet<(u8, u8, u8)>,
    buttons: &Buttons,
) -> Option<io::Error> {
    let mut pending = Vec::new();
    let mut chunk = [0u8; 1024];
    let question = format!("IBUS SEND 1 {}", frame::pdc_question());
    let mut asking = false;
    let mut ask_at = Instant::now();
    while !flags.stop.load(Ordering::Relaxed) {
        // The time as it is now, not when Settings asked.
        if flags.clock.swap(false, Ordering::Relaxed) {
            let command = clock_command(&local_time());
            match port.send(&command) {
                Ok(()) => info!(%command, "asked the board to set the car's clock"),
                Err(e) => warn!(%e, "could not ask the board to set the car's clock"),
            }
        }
        let ask = flags.pdc.load(Ordering::Relaxed) && state.lock().unwrap().reverse == Some(true);
        if ask != asking {
            asking = ask;
            if ask {
                info!(%question, "asking the PDC for its distances");
            } else {
                info!("no longer asking the PDC");
            }
        }
        let mut wait = READ_WAIT;
        if ask {
            let now = Instant::now();
            if now >= ask_at {
                if let Err(e) = port.send(&question) {
                    warn!(%e, "could not ask the PDC for its distances");
                }
                ask_at = now + PDC_INTERVAL;
            }
            wait = wait.min(ask_at.saturating_duration_since(Instant::now()));
        }
        let n = match port.read(&mut chunk, wait) {
            Ok(n) => n,
            Err(e) => return Some(e),
        };
        pending.extend_from_slice(&chunk[..n]);
        while let Some(end) = pending.iter().position(|&byte| byte == b'\n') {
            received(
                &String::from_utf8_lossy(&pending[..end]),
                state,
                undecoded,
                buttons,
            );
            pending.drain(..=end);
        }
        if pending.len() > MAX_LINE {
            state.lock().unwrap().bad_lines += 1;
            pending.clear();
        }
    }
    None
}

fn received(
    line: &str,
    state: &Mutex<State>,
    undecoded: &mut HashSet<(u8, u8, u8)>,
    buttons: &Buttons,
) {
    if let Some(picture) = frame::picture(line) {
        if state.lock().unwrap().picture.replace(picture) != Some(picture) {
            info!(?picture, "the display's picture");
        }
        return;
    }
    // The board's answer to the clock's command, or to one it does not know,
    // as a firmware from before it says.
    let reply = line.trim();
    if reply.starts_with("TIME") || reply.starts_with("ERROR") {
        info!(reply, "the board replied");
        return;
    }
    match frame::parse_line(line) {
        Ok(Some(frame)) => {
            let reading = frame::decode(&frame);
            let press = frame::button(&frame);
            if let Some(press) = press {
                let picture = state.lock().unwrap().picture;
                if picture == Some(Picture::Pi) {
                    debug!(?press, "I-Bus button");
                    for input in inputs(press, &buttons.bindings) {
                        let _ = buttons.events.send(Event::Input(input));
                    }
                } else {
                    debug!(
                        ?press,
                        ?picture,
                        "I-Bus button dropped: not NavBridge's picture"
                    );
                }
            }
            let kind = (frame.source, frame.destination, frame.message[0]);
            // Each kind once, to find out what else the car sends.
            if reading.is_none() && press.is_none() && undecoded.insert(kind) {
                debug!(
                    source = %format!("{:02X}", kind.0),
                    destination = %format!("{:02X}", kind.1),
                    message = %format!("{:02X}", kind.2),
                    "I-Bus message not decoded"
                );
            }
            if state.lock().unwrap().frame(reading, Instant::now()) {
                debug!(?reading, "I-Bus reading");
                let _ = buttons.events.send(Event::Changed);
            }
        }
        Ok(None) => {}
        Err(e) => {
            debug!(%e, line, "damaged I-Bus line");
            state.lock().unwrap().bad_lines += 1;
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

/// The Pi's local time now, in its time zone.
fn local_time() -> libc::tm {
    // SAFETY: localtime_r fills the tm it is given, from the current time.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut local: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut local);
        local
    }
}

/// The Pi's clock is synchronized, by chrony or systemd-timesyncd, from GNSS
/// or the network, as `timedatectl` reports it.
pub fn clock_synced() -> bool {
    // SAFETY: with no mode bits, adjtimex only reads the kernel's clock state
    // into the timex it is given.
    unsafe {
        let mut timex: libc::timex = std::mem::zeroed();
        libc::adjtimex(&mut timex) >= 0 && timex.status & libc::STA_UNSYNC == 0
    }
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
    /// Why the interface is not open; `None` while it is.
    problem: Option<String>,
    /// The picture the board last said the display shows; `None` until it
    /// says, which drops the buttons as for the navigation's.
    picture: Option<Picture>,
    /// When the cluster said the ignition went off, until it says otherwise;
    /// it outlasts the bus falling asleep and the interface going away.
    ignition_off_at: Option<Instant>,
    shutdown_delay: Option<Duration>,
    frames: u64,
    bad_lines: u64,
    heard_at: Option<Instant>,
    ignition: Option<Ignition>,
    /// km/h, rpm, and when the cluster sent them.
    speed: Option<(u16, u16, Instant)>,
    /// Outside and coolant, in °C.
    temperatures: Option<(i8, i8)>,
    /// The on-board computer's range, in km, and consumption, in tenths of a
    /// litre per 100 km: they hold until it sends them again.
    range_km: Option<u16>,
    consumption_dl: Option<u16>,
    /// The cluster says so when they change: they hold until then.
    handbrake: Option<bool>,
    reverse: Option<bool>,
    /// The light module says so when it changes: it holds until then.
    low_beam: Option<bool>,
    /// The PDC's last answer, and when it came.
    pdc: Option<(PdcDistances, Instant)>,
}

impl State {
    fn opened(&mut self) {
        self.problem = None;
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

    /// Nothing the interface said before holds any more; the counts stay.
    fn closed(&mut self, problem: String) {
        *self = Self {
            problem: Some(problem),
            frames: self.frames,
            bad_lines: self.bad_lines,
            ignition_off_at: self.ignition_off_at,
            shutdown_delay: self.shutdown_delay,
            ..Self::default()
        };
    }

    /// A valid frame, and what it says if NavBridge knows the message.
    /// Returns whether a reading changed.
    fn frame(&mut self, reading: Option<Reading>, now: Instant) -> bool {
        self.frames += 1;
        self.heard_at = Some(now);
        match reading {
            Some(Reading::Ignition(ignition)) => {
                self.ignition_changed(ignition, now);
                self.ignition.replace(ignition) != Some(ignition)
            }
            Some(Reading::Speed { kmh, rpm }) => self
                .speed
                .replace((kmh, rpm, now))
                .is_none_or(|(old_kmh, old_rpm, _)| (old_kmh, old_rpm) != (kmh, rpm)),
            Some(Reading::Temperatures { outside, coolant }) => {
                self.temperatures.replace((outside, coolant)) != Some((outside, coolant))
            }
            Some(Reading::Range(km)) => std::mem::replace(&mut self.range_km, km) != km,
            Some(Reading::Consumption(dl)) => std::mem::replace(&mut self.consumption_dl, dl) != dl,
            Some(Reading::Sensors { handbrake, reverse }) => {
                let pulled = self.handbrake.replace(handbrake) != Some(handbrake);
                let shifted = self.reverse.replace(reverse) != Some(reverse);
                if shifted {
                    info!(reverse, "reverse gear");
                }
                pulled || shifted
            }
            Some(Reading::LowBeam(on)) => self.low_beam.replace(on) != Some(on),
            Some(Reading::Pdc(distances)) => self
                .pdc
                .replace((distances, now))
                .is_none_or(|(old, _)| old != distances),
            None => false,
        }
    }

    fn snapshot(&self, now: Instant) -> VehicleSnapshot {
        let mut vehicle = VehicleSnapshot {
            interface: self.problem.is_none(),
            frames: self.frames,
            bad_lines: self.bad_lines,
            ..Default::default()
        };
        let recent = |at: Instant, limit: Duration| now.saturating_duration_since(at) < limit;
        if let Some(problem) = &self.problem {
            vehicle.status = problem.clone();
            return vehicle;
        }
        if !self.heard_at.is_some_and(|at| recent(at, SILENCE)) {
            vehicle.status = "No I-Bus traffic".into();
            return vehicle;
        }
        vehicle.status = "Receiving".into();
        vehicle.ignition = self.ignition;
        // With the ignition off, the engine is not running, whatever was last heard.
        let running = !matches!(self.ignition, Some(Ignition::Off | Ignition::Accessory));
        if let Some((kmh, rpm, at)) = self.speed {
            if running && recent(at, SPEED_EXPIRY) {
                vehicle.speed_kmh = Some(kmh);
                vehicle.rpm = Some(rpm);
            }
        }
        if let Some((outside, coolant)) = self.temperatures {
            vehicle.outside_c = Some(outside);
            vehicle.coolant_c = Some(coolant);
        }
        vehicle.range_km = self.range_km;
        vehicle.consumption_dl = self.consumption_dl;
        vehicle.handbrake = self.handbrake;
        vehicle.reverse = self.reverse;
        vehicle.low_beam = self.low_beam;
        vehicle.pdc = self
            .pdc
            .filter(|&(_, at)| recent(at, PDC_EXPIRY))
            .map(|(distances, _)| distances);
        vehicle
    }
}
