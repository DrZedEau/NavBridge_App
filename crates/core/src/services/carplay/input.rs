//! The car's input for the iPhone, as the HID devices GET /info offers
//! (`session`): the car's keys and the phone's home key as the knob's
//! reports, touches on the view as the touch screen's. Each report goes on
//! the event channel as hidSendReport, as LIVI sends them.
//!
//! The knob's report is four bytes: its buttons (select, home, back, from
//! the lowest bit), then X, Y and the wheel, each a signed step. The keys act
//! as Android Auto's do: left and right turn the knob, up and down nudge it,
//! and select, back and home are tapped when pressed, each a report and then
//! the one that lets go. The touch screen's report is six bytes a finger: its
//! index, whether it touches, then X and Y in the screen's pixels, each two
//! bytes little-endian; on a 4:3 panel, a touch on the UI lands in the
//! 640x480 the iPhone draws in, between its margins, as Android Auto's
//! touches do. The media and telephony keys are their devices': a
//! byte, the key's place in its list, then 0 to let go. A call is answered
//! with the hook switch and ended with drop, as LIVI does.
//!
//! The phone's other actions are commands of their own: the voice assistant
//! is requestSiri, pressed (2) then let go (3), as LIVI asks it; the maps,
//! media and calendar screens are requestUI with the app's URL. The car's
//! state goes as LIVI sends it: night mode as setNightMode, and the driving
//! restrictions as setLimitedUI.

use std::sync::mpsc::Receiver;
use std::thread;

use super::bplist::{dict, Value};
use super::keys::hex;
use super::session::{
    KNOB_UID, MEDIA_UID, SCREEN_PIXELS, TELEPHONY_UID, TOUCH_CONTACTS, TOUCH_UID,
};
use super::streams::EventChannel;
use crate::services::android_auto::LentInput;
use navbridge_common::{NavigationKey, PhoneAction, TouchKind};
use tracing::{debug, info, warn};

/// The knob's buttons.
pub const KNOB_SELECT: u8 = 1;
pub const KNOB_HOME: u8 = 1 << 1;
pub const KNOB_BACK: u8 = 1 << 2;

/// The media keys, by their place in the media device's list.
pub const MEDIA_PLAY_PAUSE: u8 = 1;
pub const MEDIA_NEXT: u8 = 2;
pub const MEDIA_PREVIOUS: u8 = 3;

/// The telephony keys, by their place in the telephony device's list.
pub const TELEPHONY_HOOK_SWITCH: u8 = 1;
pub const TELEPHONY_DROP: u8 = 3;

/// requestSiri's actions.
const SIRI_DOWN: i32 = 2;
const SIRI_UP: i32 = 3;

/// The URLs requestUI opens an app with. maps: is CarPlay's own; the media
/// screen's is a guess, as LIVI names none, and the calendar's is the iPhone
/// Calendar's own scheme.
pub const MAPS_URL: &str = "maps:";
pub const MEDIA_URL: &str = "nowplaying:";
pub const CALENDAR_URL: &str = "calshow:";

/// The knob's report: its buttons, then its X, Y and wheel steps.
pub fn knob_report(buttons: u8, x: i8, y: i8, wheel: i8) -> [u8; 4] {
    [buttons, x as u8, y as u8, wheel as u8]
}

/// The touch screen's report: the first finger, touching or not, at `x`
/// and `y` in the screen's pixels; the others up.
pub fn touch_report(touching: bool, x: u32, y: u32) -> Vec<u8> {
    let (width, height) = SCREEN_PIXELS;
    let x = x.min(u32::from(width) - 1) as u16;
    let y = y.min(u32::from(height) - 1) as u16;
    let mut report = Vec::with_capacity(6 * TOUCH_CONTACTS);
    for finger in 0..TOUCH_CONTACTS {
        let first = finger == 0;
        report.push(finger as u8);
        report.push(u8::from(first && touching));
        report.extend((if first { x } else { 0 }).to_le_bytes());
        report.extend((if first { y } else { 0 }).to_le_bytes());
    }
    report
}

/// The reports that stand for `input`, each for its device; none for what
/// CarPlay has no device for. A touch is at X and Y in the picture the UI
/// shows: the screen's but for the `margin` columns the iPhone leaves black,
/// half on each side.
pub fn reports(input: LentInput, margin: u32) -> Vec<(u32, Vec<u8>)> {
    let knob = |buttons, x, y, wheel| (KNOB_UID, knob_report(buttons, x, y, wheel).to_vec());
    // A step or a button, then the knob at rest.
    let tap = |report| vec![report, knob(0, 0, 0, 0)];
    let media = |key: u8| vec![(MEDIA_UID, vec![key]), (MEDIA_UID, vec![0])];
    let telephony = |key: u8| vec![(TELEPHONY_UID, vec![key]), (TELEPHONY_UID, vec![0])];
    match input {
        LentInput::Key(key, true) => tap(match key {
            NavigationKey::Select => knob(KNOB_SELECT, 0, 0, 0),
            NavigationKey::Back => knob(KNOB_BACK, 0, 0, 0),
            NavigationKey::Left => knob(0, 0, 0, -1),
            NavigationKey::Right => knob(0, 0, 0, 1),
            NavigationKey::Up => knob(0, 0, -1, 0),
            NavigationKey::Down => knob(0, 0, 1, 0),
        }),
        LentInput::Key(_, false) => Vec::new(),
        LentInput::Phone(PhoneAction::PhoneHome) => tap(knob(KNOB_HOME, 0, 0, 0)),
        LentInput::Phone(PhoneAction::PlayPause) => media(MEDIA_PLAY_PAUSE),
        LentInput::Phone(PhoneAction::NextTrack) => media(MEDIA_NEXT),
        LentInput::Phone(PhoneAction::PreviousTrack) => media(MEDIA_PREVIOUS),
        LentInput::Phone(PhoneAction::AnswerCall) => telephony(TELEPHONY_HOOK_SWITCH),
        LentInput::Phone(PhoneAction::EndCall) => telephony(TELEPHONY_DROP),
        LentInput::Phone(_) | LentInput::Night(_) | LentInput::Restricted(_) => Vec::new(),
        LentInput::Touch(kind, x, y) => {
            let shown = u32::from(SCREEN_PIXELS.0).saturating_sub(margin);
            let x = margin / 2 + x.min(shown.saturating_sub(1));
            vec![(TOUCH_UID, touch_report(kind != TouchKind::Up, x, y))]
        }
    }
}

/// The commands that stand for `input`, beside the reports.
pub fn commands(input: LentInput) -> Vec<Value> {
    let request_ui = |url: &str| {
        dict([
            ("type", "requestUI".into()),
            ("params", dict([("url", url.into())])),
        ])
    };
    let siri = |action: i32| {
        dict([
            ("type", "requestSiri".into()),
            ("params", dict([("siriAction", action.into())])),
        ])
    };
    let command = |kind: &str, key: &str, on: bool| {
        dict([("type", kind.into()), ("params", dict([(key, on.into())]))])
    };
    match input {
        LentInput::Night(night) => vec![command("setNightMode", "nightMode", night)],
        LentInput::Restricted(limited) => vec![command("setLimitedUI", "limitedUI", limited)],
        LentInput::Phone(PhoneAction::VoiceAssistant) => vec![siri(SIRI_DOWN), siri(SIRI_UP)],
        LentInput::Phone(PhoneAction::OpenMaps) => vec![request_ui(MAPS_URL)],
        LentInput::Phone(PhoneAction::OpenMedia) => vec![request_ui(MEDIA_URL)],
        LentInput::Phone(PhoneAction::PhoneCalendar) => vec![request_ui(CALENDAR_URL)],
        _ => Vec::new(),
    }
}

/// hidSendReport: `report` from the device `uid`.
pub fn hid_send_report(uid: u32, report: &[u8]) -> Value {
    dict([
        ("type", "hidSendReport".into()),
        ("uuid", format!("{uid:x}").into()),
        ("hidReport", Value::Data(report.to_vec())),
    ])
}

/// Sends the iPhone the UI's `input` on `events` until the view is back;
/// the iPhone leaves `margin` columns black, half on each side.
pub fn follow_input(input: Receiver<LentInput>, events: EventChannel, margin: u32) {
    let spawned = thread::Builder::new()
        .name("carplay-input".into())
        .spawn(move || {
            for input in input {
                let mut sent: Vec<Value> = reports(input, margin)
                    .into_iter()
                    .map(|(uid, report)| {
                        let uid_hex = format!("{uid:x}");
                        if uid == TELEPHONY_UID {
                            info!(?input, uid = uid_hex, report = %hex(&report), "CarPlay: a call key for the iPhone");
                        } else {
                            debug!(?input, uid = uid_hex, report = %hex(&report), "CarPlay: input for the iPhone");
                        }
                        hid_send_report(uid, &report)
                    })
                    .collect();
                for command in commands(input) {
                    info!(?input, %command, "CarPlay: a request for the iPhone");
                    sent.push(command);
                }
                // A key's release says nothing more: its press was tapped.
                if sent.is_empty() && !matches!(input, LentInput::Key(_, false)) {
                    info!(?input, "CarPlay: nothing to send the iPhone for this input");
                }
                for command in sent {
                    match events.command(&command) {
                        Ok(true) => {}
                        Ok(false) => warn!(?input, "CarPlay: no event channel for the input"),
                        Err(e) => warn!(%e, ?input, "CarPlay: the input could not be sent"),
                    }
                }
            }
        });
    if let Err(e) = spawned {
        warn!(%e, "CarPlay: no thread for the car's input");
    }
}
