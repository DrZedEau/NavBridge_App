//! The core, over its socket: what it last said, and the commands sent to it.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use navbridge_common::ipc_client::{self, IpcEvent};
use navbridge_common::{
    AppSnapshot, ClientCommand, Ignition, PairedPhone, PhoneId, ProjectionPhase, ServerEvent,
    Setting,
};
use serde::Serialize;

const RECONNECT_MS: u64 = 2_000;
/// How long the page waits for the core's answer.
const ANSWER: Duration = Duration::from_secs(2);

pub struct Core {
    commands: Mutex<Sender<ClientCommand>>,
    known: Mutex<Known>,
    answered: Condvar,
}

#[derive(Default)]
struct Known {
    connected: bool,
    /// It has said how the car is, too.
    heard: bool,
    snapshot: AppSnapshot,
    settings: Vec<Setting>,
    /// Counts the core's lists of settings.
    lists: u64,
    /// And its starts, or the connections to it.
    starts: u64,
}

/// What the page shows. The hotspot's password stays out of it.
#[derive(Debug, Serialize)]
pub struct State {
    /// NavBridge itself runs, and answers.
    pub running: bool,
    pub settings: Vec<Setting>,
    pub phones: Vec<PairedPhone>,
    pub preferred: Option<PhoneId>,
    pub pairing_left: Option<u64>,
}

impl Core {
    pub fn connect(socket: String) -> (Self, Receiver<IpcEvent>) {
        let (commands, events) = ipc_client::spawn("navbridge-helper", socket, RECONNECT_MS, || {});
        (Self::with(commands), events)
    }

    fn with(commands: Sender<ClientCommand>) -> Self {
        Self {
            commands: Mutex::new(commands),
            known: Mutex::default(),
            answered: Condvar::new(),
        }
    }

    pub fn send(&self, command: ClientCommand) {
        let _ = self.commands.lock().unwrap().send(command);
    }

    /// Takes the core's messages for `time`.
    pub fn follow(&self, events: &Receiver<IpcEvent>, time: Duration) {
        let until = Instant::now() + time;
        loop {
            match events.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(event) => self.take(event),
                Err(RecvTimeoutError::Timeout) => return,
                // The connection's thread only ends with this program.
                Err(RecvTimeoutError::Disconnected) => return std::thread::sleep(time),
            }
        }
    }

    fn take(&self, event: IpcEvent) {
        let mut known = self.known.lock().unwrap();
        match event {
            IpcEvent::Connected => {
                known.connected = true;
                known.starts += 1;
            }
            IpcEvent::Disconnected(_) => {
                *known = Known {
                    lists: known.lists,
                    starts: known.starts,
                    ..Known::default()
                };
                self.answered.notify_all();
            }
            IpcEvent::Server(ServerEvent::Snapshot { snapshot }) => {
                known.snapshot = *snapshot;
                known.heard = true;
            }
            IpcEvent::Server(ServerEvent::Settings { settings }) => {
                known.settings = settings;
                known.lists += 1;
                self.answered.notify_all();
            }
            IpcEvent::Server(_) => {}
        }
    }

    /// Sends `command`, which the core answers with its settings, and waits
    /// for them.
    fn ask(&self, command: ClientCommand) -> bool {
        let known = self.known.lock().unwrap();
        if !known.connected {
            return false;
        }
        let before = known.lists;
        self.send(command);
        let (_known, timeout) = self
            .answered
            .wait_timeout_while(known, ANSWER, |known| {
                known.connected && known.lists == before
            })
            .unwrap();
        !timeout.timed_out()
    }

    /// Sets a setting; the state then has what became of it.
    pub fn set(&self, key: String, value: String) -> bool {
        self.ask(ClientCommand::Set { key, value })
    }

    /// The settings and phones as they are now.
    pub fn state(&self) -> State {
        // Phones paired from elsewhere show up in a later snapshot.
        self.send(ClientCommand::ListPhones);
        let answered = self.ask(ClientCommand::ListSettings);
        self.known(answered)
    }

    /// As the core last said.
    pub fn known(&self, answered: bool) -> State {
        let known = self.known.lock().unwrap();
        let phones = &known.snapshot.phones;
        State {
            running: answered && known.connected,
            settings: known.settings.clone(),
            phones: phones.paired.clone(),
            preferred: phones.preferred.clone(),
            pairing_left: phones.pairing_left,
        }
    }

    /// The core runs, and has said how the car is.
    pub fn connected(&self) -> bool {
        let known = self.known.lock().unwrap();
        known.connected && known.heard
    }

    /// Changes whenever the core has started, and so has forgotten what it was
    /// told.
    pub fn starts(&self) -> u64 {
        self.known.lock().unwrap().starts
    }

    /// The car moves, or is about to in reverse.
    pub fn moving(&self) -> bool {
        let vehicle = &self.known.lock().unwrap().snapshot.vehicle;
        vehicle.speed_kmh.is_some_and(|kmh| kmh > 0) || vehicle.reverse == Some(true)
    }

    /// Why no update may start now: what the driver has to do first.
    pub fn blocks_updates(&self) -> Option<&'static str> {
        if self.moving() {
            return Some("Stop the car first.");
        }
        let ignition = self.known.lock().unwrap().snapshot.vehicle.ignition;
        // The board soon turns the Pi off.
        (ignition == Some(Ignition::Off)).then_some("Turn the ignition on first.")
    }

    /// The firmware of a board that can be updated, while it is connected.
    pub fn board_firmware(&self) -> Option<String> {
        let known = self.known.lock().unwrap();
        known.snapshot.vehicle.firmware.clone()
    }

    /// The car moves, or a phone's session is starting over Bluetooth: not the
    /// time to try a phone's connection.
    pub fn busy(&self) -> bool {
        self.moving()
            || self.known.lock().unwrap().snapshot.projection.phase == ProjectionPhase::Starting
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use navbridge_common::SettingKind;
    use std::sync::mpsc;
    use std::sync::Arc;
    use std::thread;

    /// A core with one setting, which takes any value but "Mirror", and one
    /// phone.
    pub(crate) fn stand_in() -> Arc<Core> {
        let (commands, received) = mpsc::channel();
        let core = Arc::new(Core::with(commands));
        core.take(IpcEvent::Connected);
        let mut snapshot = AppSnapshot::default();
        snapshot.phones.password = Some("hotspot secret".into());
        snapshot.phones.paired = vec![PairedPhone {
            id: PhoneId("/phone".into()),
            name: "Pixel".into(),
        }];
        core.take(IpcEvent::Server(ServerEvent::Snapshot {
            snapshot: Box::new(snapshot),
        }));
        let answering = Arc::downgrade(&core);
        thread::spawn(move || {
            let mut value = "None".to_string();
            while let Ok(command) = received.recv() {
                match command {
                    ClientCommand::Set { value: asked, .. } if asked != "Mirror" => value = asked,
                    ClientCommand::Set { .. } | ClientCommand::ListSettings => {}
                    _ => continue,
                }
                let Some(core) = answering.upgrade() else {
                    return;
                };
                core.take(IpcEvent::Server(ServerEvent::Settings {
                    settings: vec![Setting {
                        key: "REVERSE".into(),
                        value: value.clone(),
                        kind: SettingKind::Choice(vec!["None".into(), "PDC".into()]),
                    }],
                }));
            }
        });
        core
    }

    #[test]
    fn a_setting_is_answered_with_what_became_of_it() {
        let core = stand_in();
        assert_eq!(core.state().settings[0].value, "None");
        assert!(core.set("REVERSE".into(), "PDC".into()));
        assert_eq!(core.known(true).settings[0].value, "PDC");
        assert!(core.set("REVERSE".into(), "Mirror".into()));
        assert_eq!(core.known(true).settings[0].value, "PDC");
    }

    #[test]
    fn the_page_never_gets_the_hotspots_password() {
        let state = serde_json::to_string(&stand_in().state()).unwrap();
        assert!(state.contains("Pixel"));
        assert!(!state.contains("secret") && !state.contains("password"));
    }

    #[test]
    fn an_update_waits_for_a_car_that_stands_still_with_its_ignition_on() {
        let core = stand_in();
        let with = |speed, reverse, ignition| {
            let mut snapshot = AppSnapshot::default();
            snapshot.vehicle.speed_kmh = speed;
            snapshot.vehicle.reverse = reverse;
            snapshot.vehicle.ignition = ignition;
            let snapshot = Box::new(snapshot);
            core.take(IpcEvent::Server(ServerEvent::Snapshot { snapshot }));
            core.blocks_updates()
        };
        // Without a car too, as on a bench.
        assert_eq!(with(None, None, None), None);
        assert_eq!(with(Some(0), Some(false), Some(Ignition::On)), None);
        assert_eq!(with(Some(0), None, Some(Ignition::Accessory)), None);
        assert!(with(Some(3), None, Some(Ignition::On)).is_some());
        assert!(with(Some(0), Some(true), Some(Ignition::On)).is_some());
        assert!(with(None, None, Some(Ignition::Off)).is_some());
    }

    #[test]
    fn a_stopped_core_answers_at_once_and_knows_nothing() {
        let core = stand_in();
        core.take(IpcEvent::Disconnected("stopped".into()));
        let started = Instant::now();
        let state = core.state();
        assert!(started.elapsed() < ANSWER / 2);
        assert!(!state.running && state.settings.is_empty() && state.phones.is_empty());
    }
}
