//! The projection's view, lent to a phone that runs a session of its own, as
//! CarPlay's iPhone does. Its video goes through a decoder of its own into
//! the frames the UI shows, and the UI sees a phone that connects, streams and
//! leaves, as for Android Auto, and the car's keys and the view's touches go
//! to it. One phone at a time: while an Android phone is connected the view
//! is not lent. While Android Auto's session thread waits for a phone it
//! leaves the projection's state alone.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, RwLock};

use super::{EventSender, State};
use crate::services::frames::FrameSize;
use crate::services::video::{PushResult, VideoPipeline};
use navbridge_common::{
    NavigationKey, PhoneAction, ProjectionEvent, ProjectionPhase, ProjectionSnapshot, TouchKind,
    VideoCodec,
};
use tracing::{debug, info};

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

/// Lends the view: the projection's state, its events for the UI, and where
/// and at what size its frames go.
#[derive(Clone)]
pub struct ProjectionScreen {
    pub(super) state: Arc<RwLock<State>>,
    pub(super) events: EventSender,
    pub(super) frame_path: PathBuf,
    pub(super) frame_size: FrameSize,
    /// A hardware decoder is tried first, as core.toml's decoder allows.
    pub(super) hardware: bool,
    /// Where the UI's input goes while the view is lent.
    pub(super) input: Arc<Mutex<Option<SyncSender<LentInput>>>>,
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
            match VideoPipeline::start(&self.frame_path, self.hardware, self.frame_size.clone()) {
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
