//! The Android Auto service as the core's main loop sees it: commands for the
//! session thread, and the projection's state, snapshot and events.

use std::io;
use std::os::fd::BorrowedFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};

use super::lent::{LentInput, ProjectionScreen};
use super::listen::WirelessListener;
use super::runner::{runner, Setup};
use super::{Command, EventReceiver, Inbox, State};
use crate::config::{AndroidAutoConfig, AudioConfig, DecoderChoice};
use crate::services::events;
use crate::services::frames::FrameSize;
use crate::services::gnss::GnssUpdate;
use crate::services::video::VideoCodecs;
use crate::services::wifi::HOTSPOT_IP;
use crate::settings::Settings;
use navbridge_common::{
    CodecChoice, NavigationKey, PhoneAction, ProjectionEvent, ProjectionPhase, ProjectionSnapshot,
    TouchKind, UiSize, VehicleSnapshot, UI_HEIGHT,
};
use tracing::{debug, error, info, warn};

/// What the service asks of the car's Bluetooth. The core's main loop gives
/// it, so that this service does not depend on the Bluetooth one, which uses
/// this one's wireless handshake.
#[derive(Clone, Copy)]
pub struct CarBluetooth {
    /// The car's address while something can take calls on it.
    pub hands_free_address: fn() -> Option<String>,
    /// Whether the car has paired with the phone at this address.
    pub paired: fn(&str) -> bool,
    /// Opens the hands-free connection with the paired phone at this address,
    /// for its calls, unless it is open; returns at once.
    pub connect_hands_free: fn(&str),
}

pub struct ProjectionService {
    pub(super) state: Arc<RwLock<State>>,
    pub(super) settings: Arc<Settings>,
    pub(super) frame_size: FrameSize,
    pub(super) tx: SyncSender<Command>,
    pub(super) wake: SyncSender<()>,
    pub(super) events: EventReceiver,
    pub(super) stop: Arc<AtomicBool>,
    pub(super) worker: Option<JoinHandle<()>>,
    hotspot: Arc<WirelessListener>,
    /// The view, as CarPlay borrows it.
    pub(super) screen: ProjectionScreen,
}

impl ProjectionService {
    /// settings.toml, kept in `settings`, has the UI size, the codec and the
    /// aspect ratio, for the size frames start at. Decoded video goes to
    /// `frame_path`, for the UI.
    pub fn start(
        config: AndroidAutoConfig,
        audio: AudioConfig,
        frame_path: PathBuf,
        settings: Arc<Settings>,
        wireless: bool,
        bluetooth: CarBluetooth,
    ) -> io::Result<Self> {
        let saved = settings.saved();
        let state = Arc::new(RwLock::new(State {
            projection: ProjectionSnapshot {
                dpi: saved.effective_dpi(),
                codec: saved.video_codec.unwrap_or_default(),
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
        let (tx, commands) = mpsc::sync_channel(128);
        // One pending wakeup covers everything queued before the thread runs.
        let (wake, woken) = mpsc::sync_channel(1);
        let (event_tx, events) = events::channel()?;
        let stop = Arc::new(AtomicBool::new(false));
        let inbox = Inbox {
            commands,
            wake: wake.clone(),
            woken,
        };
        let (s, end) = (state.clone(), stop.clone());
        // In settings.toml's shape, so that a phone that connects before
        // the UI gets its margins at once.
        let frame_size = FrameSize::default();
        frame_size.set(saved.aspect_ratio.unwrap_or_default().ui_width(), UI_HEIGHT);
        let video_size = frame_size.clone();
        let codecs = Arc::new(VideoCodecs::new(
            config.projection.decoder == DecoderChoice::Auto,
        ));
        let screen = ProjectionScreen {
            state: state.clone(),
            events: event_tx.clone(),
            frame_path: frame_path.clone(),
            frame_size: frame_size.clone(),
            codecs: codecs.clone(),
            input: Arc::default(),
            carplay_end: Arc::default(),
        };
        let carplay_end = screen.carplay_end.clone();
        let hotspot = Arc::new(WirelessListener::new(
            (HOTSPOT_IP, super::wireless::PORT).into(),
            wireless,
        ));
        let listener = hotspot.clone();
        let worker = thread::spawn(move || {
            let setup = Setup {
                config,
                audio,
                frame_path,
                frame_size: video_size,
                codecs,
                bluetooth,
                hotspot: listener,
                carplay_end,
            };
            if let Err(e) = runner(setup, s.clone(), inbox, event_tx, end) {
                error!(%e, "Android Auto stopped");
                let mut state = s.write().unwrap();
                state.projection.phase = ProjectionPhase::Error;
                state.projection.status = e.clone();
                state.failure = Some(e);
            }
        });
        Ok(Self {
            state,
            settings,
            frame_size,
            tx,
            wake,
            events,
            stop,
            worker: Some(worker),
            hotspot,
            screen,
        })
    }
    fn command(&self, c: Command) {
        if self.tx.try_send(c).is_err() {
            warn!("projection command queue unavailable");
            return;
        }
        let _ = self.wake.try_send(());
    }
    pub fn resume_session(&self) {
        self.command(Command::Resume)
    }
    /// Wake the session to renegotiate the size of the phone's interface. The
    /// latest setting survives a full command queue and is also used on the
    /// next connection.
    pub fn set_ui_size(&self, size: UiSize) {
        if self.screen.change_dpi(size.dpi()) {
            let _ = self.wake.try_send(());
        }
        self.settings.update(|saved| saved.ui_size = Some(size));
    }
    /// Renegotiate the active projection on a change of preference.
    pub fn set_codec(&self, codec: CodecChoice) {
        if self.screen.change_codec(codec) {
            let _ = self.wake.try_send(());
        }
        self.settings
            .update(|saved| saved.video_codec = Some(codec));
    }
    /// The size the UI shows projection frames at: 400x240 or, on a 4:3 panel,
    /// 320x240, or twice either for a UI drawn twice as large. A change of
    /// shape starts a running session again, as the phone's margins must follow.
    pub fn set_frame_size(&self, width: u32, height: u32) {
        if !FrameSize::CHOICES.contains(&(width, height)) {
            warn!(
                width,
                height, "projection frame size not offered; keeping it"
            );
            return;
        }
        if self.screen.change_frame_size(width, height) {
            info!(width, height, "projection frames at the UI's size");
            let _ = self.wake.try_send(());
        }
    }

    /// The size the UI asks frames at, which follows its changes: for the
    /// reverse camera's frames too.
    pub fn frame_size(&self) -> FrameSize {
        self.frame_size.clone()
    }
    pub fn set_night_mode(&self, night: bool) {
        self.state.write().unwrap().night = night;
        self.command(Command::Night(night));
        self.screen.give(LentInput::Night(night));
    }
    /// Kept for the next phone too, as night mode is. While the I-Bus is
    /// read, the car's handbrake is the parking brake instead.
    pub fn set_parking_brake(&self, engaged: bool) {
        let restricted = {
            let mut s = self.state.write().unwrap();
            if s.speedometer {
                debug!(
                    engaged,
                    "parking brake ignored: the I-Bus reports the handbrake"
                );
                return;
            }
            let was = s.restricted();
            s.parked = engaged;
            (s.restricted() != was).then(|| s.restricted())
        };
        info!(engaged, "parking brake");
        self.command(Command::ParkingBrake(engaged));
        if let Some(restricted) = restricted {
            self.screen.give(LentInput::Restricted(restricted));
        }
    }
    /// For the GNSS service: whether a receiver is connected, and its fixes.
    pub fn gnss_input(&self) -> impl Fn(GnssUpdate) + Send + 'static {
        let (state, tx, wake) = (self.state.clone(), self.tx.clone(), self.wake.clone());
        move |update| match update {
            GnssUpdate::Receiver(connected) => state.write().unwrap().gnss = connected,
            GnssUpdate::Fix(fix) => {
                if tx.try_send(Command::Location(fix)).is_ok() {
                    let _ = wake.try_send(());
                }
            }
            // Android Auto takes the fixes.
            GnssUpdate::Nmea(_) => {}
        }
    }
    /// The car's I-Bus, at each snapshot: whether it is read, so a phone
    /// connecting later is offered the speed; the speed in km/h, which a
    /// connected phone gets every time while no fresh fix gives one; the
    /// handbrake, which while the I-Bus is read is the parking brake, off
    /// until the cluster has reported it; and the low beam, whose changes set
    /// night mode: night with the headlights on, day with them off.
    pub fn set_vehicle(&self, vehicle: &VehicleSnapshot) {
        let (read, speed) = (vehicle.interface, vehicle.speed_kmh);
        let (send_speed, brake, night, restricted) = {
            let mut s = self.state.write().unwrap();
            let was = s.restricted();
            let changed = s.speed != speed;
            s.speedometer = read;
            s.speed = speed;
            let engaged = vehicle.handbrake == Some(true);
            let brake = (read && s.parked != engaged).then(|| {
                s.parked = engaged;
                engaged
            });
            let night = match vehicle.low_beam {
                Some(on) if s.low_beam != Some(on) => {
                    s.low_beam = Some(on);
                    s.night = on;
                    Some(on)
                }
                _ => None,
            };
            (
                s.projection.phone_connected && (changed || speed.is_some()),
                brake,
                night,
                (s.restricted() != was).then(|| s.restricted()),
            )
        };
        if let Some(engaged) = brake {
            info!(engaged, "handbrake");
            self.command(Command::ParkingBrake(engaged));
        }
        if let Some(on) = night {
            info!(low_beam = on, "night mode follows the headlights");
            self.command(Command::Night(on));
            self.screen.give(LentInput::Night(on));
        }
        if let Some(restricted) = restricted {
            self.screen.give(LentInput::Restricted(restricted));
        }
        if send_speed {
            self.command(Command::Speed(speed));
        }
    }
    // The UI's input goes to the phone that has the view: CarPlay's while it
    // is lent, else Android Auto's.
    pub fn navigation_input(&self, k: NavigationKey, p: bool) {
        if !self.screen.give(LentInput::Key(k, p)) {
            self.command(Command::Key(k, p))
        }
    }
    pub fn touch(&self, kind: TouchKind, x: u32, y: u32) {
        if !self.screen.give(LentInput::Touch(kind, x, y)) {
            self.command(Command::Touch(kind, x, y))
        }
    }
    pub fn phone_action(&self, a: PhoneAction) {
        if !self.screen.give(LentInput::Phone(a)) {
            self.command(Command::Phone(a))
        }
    }
    /// Wake both idle discovery and a running session. A full command queue
    /// cannot lose a mode change: the listener itself records it.
    pub fn set_wireless(&self, enabled: bool) {
        self.hotspot.set_enabled(enabled);
        self.wake_worker();
    }

    /// Ends the running session, on USB too, and starts none, until held no
    /// more. CarPlay's sessions end with wireless mode.
    pub fn hold(&self, held: bool) {
        self.state.write().unwrap().held = held;
        self.wake_worker();
    }

    fn wake_worker(&self) {
        let _ = self.wake.try_send(());
        if let Some(worker) = &self.worker {
            worker.thread().unpark();
        }
    }

    /// Asks a phone on the hotspot to end its session; a phone on USB stays.
    pub fn disconnect_wireless(&self) {
        self.command(Command::Disconnect)
    }
    /// The projection's view, for a phone with a session of its own:
    /// CarPlay's iPhone.
    pub fn screen(&self) -> ProjectionScreen {
        self.screen.clone()
    }
    pub fn snapshot(&self) -> ProjectionSnapshot {
        self.state.read().unwrap().projection.clone()
    }
    /// Why Android Auto stopped for good, as when its video decoder or its
    /// USB access failed: the core then exits, for systemd to start it again.
    pub fn failure(&self) -> Option<String> {
        let stopped = self.worker.as_ref().is_some_and(JoinHandle::is_finished);
        stopped.then(|| {
            let failure = self.state.read().unwrap().failure.clone();
            failure.unwrap_or_else(|| "the Android Auto worker stopped".into())
        })
    }
    pub fn take_events(&self) -> Vec<ProjectionEvent> {
        self.events.take()
    }
    /// Readable whenever `take_events` has something to return.
    pub fn event_fd(&self) -> BorrowedFd<'_> {
        self.events.fd()
    }
}

impl Drop for ProjectionService {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.hotspot.set_enabled(false);
        self.wake_worker();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}
