//! One phone has the projection and its sound at a time: the last one that
//! connected. An iPhone's CarPlay session starting while Android Auto runs
//! ends Android Auto's session, and that Android phone waits while CarPlay
//! runs. An Android phone connecting while CarPlay runs ends CarPlay's
//! session, and the iPhones whose iAP2 link was open then wait while it has
//! the projection; an iPhone whose link opens later takes it back. A session
//! that ends to start again, as a new UI shape asks, keeps its phone's turn:
//! the phone that waits goes on waiting for [`GRACE`].

use std::net::IpAddr;
use std::time::{Duration, Instant};

/// How long the phone that waits goes on waiting once the other's session
/// has ended, for that session to start again.
pub(super) const GRACE: Duration = Duration::from_secs(10);

/// An Android phone, as Android Auto's transport tells it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AndroidPhone {
    /// On USB: whichever is plugged in.
    Usb,
    /// On the hotspot, at its address.
    Wifi(IpAddr),
    /// Through the phone's head unit server, for development.
    Server,
}

/// What an Android phone that connects does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Arrival {
    /// The projection is free: its session starts.
    Start,
    /// It gave the projection to an iPhone, which still has it: it waits.
    Wait,
    /// An iPhone has the projection: CarPlay's sessions end, then its own
    /// starts.
    TakeFromCarPlay,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Turns {
    /// The Android phone whose session runs, from its connection to its end.
    android: Option<AndroidPhone>,
    /// When the last Android Auto session ended.
    android_left: Option<Instant>,
    /// Android Auto's session is to end: an iPhone takes the projection.
    android_yields: bool,
    /// The Android phone that gave the projection to an iPhone.
    android_waiting: Option<AndroidPhone>,
    /// CarPlay's sessions at the receiver.
    carplay: usize,
    /// When the last CarPlay session ended.
    carplay_left: Option<Instant>,
    /// How many times CarPlay gave the projection to an Android phone.
    carplay_gave: u64,
}

/// Whether `left` was less than [`GRACE`] before `now`.
fn recent(left: Option<Instant>, now: Instant) -> bool {
    left.is_some_and(|left| now.saturating_duration_since(left) < GRACE)
}

impl Turns {
    /// An Android phone connects.
    pub(super) fn android_arrives(&mut self, phone: AndroidPhone, now: Instant) -> Arrival {
        if self.android_waits(&phone, now) {
            return Arrival::Wait;
        }
        self.android_waiting = None;
        self.android = Some(phone);
        if self.carplay == 0 {
            return Arrival::Start;
        }
        self.carplay_gave += 1;
        Arrival::TakeFromCarPlay
    }

    /// Whether the Android phone `phone` waits: it gave the projection to an
    /// iPhone, whose session runs or ended less than [`GRACE`] ago.
    pub(super) fn android_waits(&self, phone: &AndroidPhone, now: Instant) -> bool {
        self.android_waiting.as_ref() == Some(phone)
            && (self.carplay > 0 || recent(self.carplay_left, now))
    }

    /// Android Auto's session has ended.
    pub(super) fn android_left(&mut self, now: Instant) {
        if self.android.take().is_some() {
            self.android_left = Some(now);
        }
        self.android_yields = false;
    }

    /// Whether Android Auto's session runs.
    pub(super) fn android(&self) -> bool {
        self.android.is_some()
    }

    /// Whether Android Auto's session is to end, for an iPhone.
    pub(super) fn android_must_yield(&self) -> bool {
        self.android_yields
    }

    /// An iPhone's CarPlay session starts; returns whether Android Auto's
    /// session has to end first.
    pub(super) fn carplay_arrives(&mut self) -> bool {
        self.carplay += 1;
        let Some(phone) = self.android.clone() else {
            return false;
        };
        self.android_yields = true;
        self.android_waiting = Some(phone);
        true
    }

    /// A CarPlay session has ended.
    pub(super) fn carplay_left(&mut self, now: Instant) {
        self.carplay = self.carplay.saturating_sub(1);
        if self.carplay == 0 {
            self.carplay_left = Some(now);
        }
    }

    /// Whether CarPlay's sessions run.
    pub(super) fn carplay(&self) -> bool {
        self.carplay > 0
    }

    /// How many times CarPlay gave the projection to an Android phone: an
    /// iPhone's iAP2 link notes it when it opens.
    pub(super) fn carplay_gave(&self) -> u64 {
        self.carplay_gave
    }

    /// Whether an iPhone whose iAP2 link opened when CarPlay had given the
    /// projection `born` times waits: an Android phone took it since, and
    /// its session runs or ended less than [`GRACE`] ago.
    pub(super) fn iphone_waits(&self, born: u64, now: Instant) -> bool {
        self.carplay_gave > born && (self.android.is_some() || recent(self.android_left, now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wifi(last: u8) -> AndroidPhone {
        AndroidPhone::Wifi(IpAddr::from([10, 42, 0, last]))
    }

    #[test]
    fn an_iphone_that_connects_takes_the_projection_from_android_auto() {
        let start = Instant::now();
        let mut turns = Turns::default();
        assert_eq!(turns.android_arrives(wifi(20), start), Arrival::Start);
        assert!(!turns.android_must_yield());
        assert!(turns.carplay_arrives(), "Android Auto's session ends first");
        assert!(turns.android_must_yield());
        turns.android_left(start);
        assert!(!turns.android());
        assert!(!turns.android_must_yield());
        // The phone tries again, while CarPlay runs: it waits.
        assert_eq!(turns.android_arrives(wifi(20), start), Arrival::Wait);
        assert!(turns.android_waits(&wifi(20), start + GRACE * 2));
        // CarPlay's session ends, to start again: the phone still waits.
        turns.carplay_left(start);
        assert_eq!(turns.android_arrives(wifi(20), start), Arrival::Wait);
        // It has not started again: the phone has the projection back.
        assert_eq!(
            turns.android_arrives(wifi(20), start + GRACE),
            Arrival::Start
        );
    }

    #[test]
    fn an_android_phone_that_connects_takes_the_projection_from_carplay() {
        let start = Instant::now();
        let mut turns = Turns::default();
        let born = turns.carplay_gave();
        assert!(!turns.carplay_arrives(), "no Android Auto session to end");
        assert_eq!(
            turns.android_arrives(wifi(20), start),
            Arrival::TakeFromCarPlay
        );
        // The iPhone's link opened before: it waits while the phone has it.
        assert!(turns.iphone_waits(born, start));
        // An iPhone whose link opens now does not.
        assert!(!turns.iphone_waits(turns.carplay_gave(), start));
        turns.carplay_left(start);
        assert!(!turns.carplay());
        // Android Auto's session ends, to start again: still the phone's.
        turns.android_left(start);
        assert!(turns.iphone_waits(born, start + GRACE / 2));
        assert_eq!(
            turns.android_arrives(wifi(20), start + GRACE / 2),
            Arrival::Start
        );
        assert!(turns.iphone_waits(born, start + GRACE * 2));
        // It leaves for good: the iPhone's session starts again.
        turns.android_left(start + GRACE);
        assert!(!turns.iphone_waits(born, start + GRACE * 2));
    }

    #[test]
    fn another_android_phone_takes_the_projection_from_carplay_at_once() {
        let start = Instant::now();
        let mut turns = Turns::default();
        assert_eq!(
            turns.android_arrives(AndroidPhone::Usb, start),
            Arrival::Start
        );
        assert!(turns.carplay_arrives());
        turns.android_left(start);
        assert!(turns.android_waits(&AndroidPhone::Usb, start));
        assert!(!turns.android_waits(&wifi(21), start));
        assert_eq!(
            turns.android_arrives(wifi(21), start),
            Arrival::TakeFromCarPlay
        );
        // The USB phone that waited no longer does: the last one connected
        // has the projection.
        assert!(!turns.android_waits(&AndroidPhone::Usb, start));
    }
}
