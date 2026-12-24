//! The projection's view, lent to a phone that runs a session of its own, as
//! CarPlay's iPhone does. Its video goes through a decoder of its own into
//! the frames the UI shows, and the UI sees a phone that connects, streams and
//! leaves, as for Android Auto, and the car's keys and the view's touches go
//! to it. One phone at a time, the last that connected, as [`super::turns`]
//! keeps it: while an Android phone is connected the view is not lent. While
//! Android Auto's session thread waits for a phone it leaves the projection's
//! state alone.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use super::{EventSender, State};
use crate::services::frames::FrameSize;
use crate::services::video::{PushResult, VideoCodecs, VideoPipeline};
use navbridge_common::{
    CodecChoice, NavigationKey, PhoneAction, ProjectionEvent, ProjectionPhase, ProjectionSnapshot,
    TouchKind, VideoCodec,
};
use tracing::{debug, info, warn};

/// What the car gives the phone that has the view: the UI's input, and the
/// car's state as Android Auto's sensors give it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LentInput {
    /// A car's key, pressed or released.
    Key(NavigationKey, bool),
    /// A touch on the view, in the phone's 800x480 picture.
    Touch(TouchKind, u32, u32),
    Phone(PhoneAction),
    /// Night mode, on or off: when the view is lent, then at each change.
    Night(bool),
    /// The driving restrictions, as Android Auto's driving status: when the
    /// view is lent, then at each change.
    Restricted(bool),
}

/// Input waiting for the phone, at most: more is dropped.
const INPUT_QUEUE: usize = 64;

/// How long a phone that takes the projection waits for the other phone's
/// session to end; its own then starts anyway.
pub(super) const HANDOVER: Duration = Duration::from_secs(3);

/// Only display changes ask the same iPhone to come back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CarPlayEndReason {
    DisplayChanged,
    AndroidTakeover,
}

pub(super) type CarPlayEnd = Arc<OnceLock<Box<dyn Fn(CarPlayEndReason) + Send + Sync>>>;

/// Waits until `done` holds or [`HANDOVER`] is up; returns whether it held.
pub(super) fn hand_over(done: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + HANDOVER;
    while !done() {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(50));
    }
    true
}

/// Lends the view: the projection's state, its events for the UI, and where
/// and at what size its frames go.
#[derive(Clone)]
pub struct ProjectionScreen {
    pub(super) state: Arc<RwLock<State>>,
    pub(super) events: EventSender,
    pub(super) frame_path: PathBuf,
    pub(super) frame_size: FrameSize,
    pub(super) codecs: Arc<VideoCodecs>,
    /// Where the UI's input goes while the view is lent.
    pub(super) input: Arc<Mutex<Option<SyncSender<LentInput>>>>,
    pub(super) carplay_end: CarPlayEnd,
}

impl ProjectionScreen {
    /// Gives `input` to the phone that has the view; false while the view is
    /// not lent, for Android Auto to take it.
    pub(super) fn give(&self, input: LentInput) -> bool {
        let Some(phone) = self.input.lock().unwrap().clone() else {
            return false;
        };
        if let Err(TrySendError::Full(input)) = phone.try_send(input) {
            debug!(?input, "the phone is behind with its input: dropped");
        }
        true
    }

    /// The columns of the 800x480 picture a phone is to leave black, half on
    /// each side, so that it draws in the UI's shape: 160 for a 4:3 UI, as
    /// Android Auto's margins.
    pub fn margin_width(&self) -> u32 {
        self.frame_size.margin_width()
    }

    /// The screen thread may still own the view while the control
    /// connection is already closed and the next iAP2 start is pending.
    pub fn carplay_has_view(&self) -> bool {
        let s = self.state.read().unwrap();
        s.projection.phone_connected && !s.turns.android()
    }

    /// An iPhone's CarPlay session starts: the projection and the sound are
    /// its own from now until the turn is dropped. An Android Auto session
    /// that runs ends first.
    pub fn carplay_turn(&self, phone: &str) -> CarPlayTurn {
        if self.state.write().unwrap().turns.carplay_arrives() {
            info!(
                phone,
                "CarPlay takes the projection: Android Auto's session ends"
            );
            if !hand_over(|| !self.state.read().unwrap().turns.android()) {
                warn!(
                    phone,
                    "Android Auto's session has not ended; CarPlay's goes on anyway"
                );
            }
        }
        CarPlayTurn {
            state: self.state.clone(),
        }
    }

    /// Register the receiver's session shutdown callback once.
    pub fn on_carplay_end_request(&self, end: impl Fn(CarPlayEndReason) + Send + Sync + 'static) {
        let _ = self.carplay_end.set(Box::new(end));
    }

    /// The UI size, as a DPI, and the codec for a CarPlay session: read once
    /// for it, together, before GET /info.
    pub fn video_preferences(&self) -> (u32, VideoCodec) {
        let (dpi, choice) = {
            let s = self.state.read().unwrap();
            (s.projection.dpi, s.projection.codec)
        };
        (dpi, self.codecs.preferred(choice))
    }

    pub(super) fn change_dpi(&self, dpi: u32) -> bool {
        self.change_display(|projection| projection.dpi = dpi)
    }

    pub(super) fn change_codec(&self, choice: CodecChoice) -> bool {
        self.change_display(|projection| projection.codec = choice)
    }

    /// Only changes to the view area require a new session. Doubling the
    /// frontend's output size keeps the same projection geometry.
    pub(super) fn change_frame_size(&self, width: u32, height: u32) -> bool {
        let previous = self.margin_width();
        if !self.frame_size.set(width, height) {
            return false;
        }
        if self.margin_width() != previous {
            self.restart_carplay();
        }
        true
    }

    fn change_display(&self, update: impl FnOnce(&mut ProjectionSnapshot)) -> bool {
        {
            let mut s = self.state.write().unwrap();
            let projection = &mut s.projection;
            let previous = (projection.dpi, projection.codec);
            update(projection);
            if previous == (projection.dpi, projection.codec) {
                return false;
            }
        }
        self.restart_carplay();
        true
    }

    fn restart_carplay(&self) {
        if self.state.read().unwrap().turns.carplay() {
            if let Some(end) = self.carplay_end.get() {
                info!("CarPlay: restarting the session for new display settings");
                end(CarPlayEndReason::DisplayChanged);
            }
        }
    }

    /// How many times CarPlay gave the projection to an Android phone: an
    /// iPhone's iAP2 link notes it when it opens, for [`Self::iphone_waits`].
    pub fn carplay_gave(&self) -> u64 {
        self.state.read().unwrap().turns.carplay_gave()
    }

    /// Whether the iPhone whose iAP2 link opened when CarPlay had given the
    /// projection `born` times waits for its session: an Android phone has
    /// taken the projection since.
    pub fn iphone_waits(&self, born: u64) -> bool {
        self.state
            .read()
            .unwrap()
            .turns
            .iphone_waits(born, Instant::now())
    }

    /// The phone asks for the car's own screen, as Android Auto's exit does.
    pub fn ask_for_car_screen(&self) {
        let _ = self.events.send(ProjectionEvent::RequestHostUi);
    }

    /// The view, for the phone `phone` and its `session` ("CarPlay"), with a
    /// decoder of its own; an error if another phone has it or the decoder
    /// does not start.
    pub fn lend(&self, phone: &str, session: &str) -> Result<LentScreen, String> {
        let decoder = {
            let mut s = self.state.write().unwrap();
            if s.projection.phone_connected {
                return Err(format!("{} has the projection", s.projection.phone_name));
            }
            s.projection.phone_connected = true;
            s.projection.phone_name = phone.into();
            s.projection.decoder.clone()
        };
        let video =
            match VideoPipeline::start(&self.frame_path, &self.codecs, self.frame_size.clone()) {
                Ok(video) => video,
                Err(e) => {
                    let mut s = self.state.write().unwrap();
                    s.projection.phone_connected = false;
                    s.projection.phone_name.clear();
                    return Err(e);
                }
            };
        video.decoder_changed();
        {
            let mut s = self.state.write().unwrap();
            s.projection.wireless = true;
            s.projection.phase = ProjectionPhase::Starting;
            s.projection.status = format!("{session} connected");
            s.projection.decoder = video.decoder();
        }
        let (phone_input, input) = mpsc::sync_channel(INPUT_QUEUE);
        // The car as it stands, before any change.
        let (night, restricted) = {
            let s = self.state.read().unwrap();
            (s.night, s.restricted())
        };
        let _ = phone_input.try_send(LentInput::Night(night));
        let _ = phone_input.try_send(LentInput::Restricted(restricted));
        *self.input.lock().unwrap() = Some(phone_input);
        let _ = self.events.send(ProjectionEvent::PhoneConnected);
        info!(phone, session, "the projection's view is lent");
        Ok(LentScreen {
            screen: self.clone(),
            video,
            session: session.into(),
            decoder,
            shown: false,
            input: Some(input),
        })
    }
}

/// An iPhone's CarPlay session has the projection; dropped, it has ended.
pub struct CarPlayTurn {
    state: Arc<RwLock<State>>,
}

impl Drop for CarPlayTurn {
    fn drop(&mut self) {
        self.state
            .write()
            .unwrap()
            .turns
            .carplay_left(Instant::now());
    }
}

/// The view while a phone has it; dropped, the phone has left.
pub struct LentScreen {
    screen: ProjectionScreen,
    video: VideoPipeline,
    session: String,
    /// Android Auto's decoder, as the snapshot named it before.
    decoder: String,
    shown: bool,
    /// The UI's input for the phone, until taken.
    input: Option<Receiver<LentInput>>,
}

impl LentScreen {
    /// The UI's input for the phone while it has the view: it ends once the
    /// view is back.
    pub fn take_input(&mut self) -> Option<Receiver<LentInput>> {
        self.input.take()
    }

    /// The codec the phone's video comes in: the decoder follows from the
    /// next access unit on.
    pub fn set_codec(&self, codec: VideoCodec) {
        self.video.set_codec(codec);
    }

    /// Queues an Annex-B access unit, or the codec's configuration. The first
    /// shows the view.
    pub fn push(&mut self, unit: &[u8]) -> PushResult {
        let pushed = self.video.push(unit);
        if self.video.stopped() {
            return PushResult::Stopped;
        }
        let changed = self.video.decoder_changed();
        if !self.shown || changed {
            let mut s = self.screen.state.write().unwrap();
            s.projection.decoder = self.video.decoder();
            if !self.shown {
                self.shown = true;
                s.projection.streaming = true;
                s.projection.phase = ProjectionPhase::Running;
                s.projection.status = format!("{} streaming over Wi-Fi", self.session);
                let _ = self.screen.events.send(ProjectionEvent::StreamingReady);
            }
        }
        pushed
    }
}

impl Drop for LentScreen {
    fn drop(&mut self) {
        self.screen.input.lock().unwrap().take();
        {
            let mut s = self.screen.state.write().unwrap();
            s.projection.phone_connected = false;
            s.projection.streaming = false;
            s.projection.wireless = false;
            s.projection.phone_name.clear();
            s.projection.phase = ProjectionPhase::WaitingForPhone;
            s.projection.status = ProjectionSnapshot::default().status;
            s.projection.decoder = std::mem::take(&mut self.decoder);
        }
        let _ = self.screen.events.send(ProjectionEvent::PhoneDisconnected);
        info!(session = %self.session, "the projection's view is back");
    }
}
