//! The page's Update section: what can be updated, and the updates themselves.
//! They need maintenance mode, which the page switches: phones' sessions are
//! held off while it is on, and while an update goes on. The Pi may use the
//! phone's internet then, and while the section is open.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use crate::backend::Core;
use crate::board::{self, Firmware};
use crate::install;
use crate::link;
use crate::progress::{Progress, Step};
use crate::releases::{Release, Releases, Standing, VERSION};
use serde::Serialize;
use tracing::info;

/// The section is open this long after the page last asked for it.
const OPEN: Duration = Duration::from_secs(10);
/// Maintenance mode ends this long after the page last asked for anything, for
/// a phone that went away with it on.
const LEFT: Duration = Duration::from_secs(600);
/// What GitHub said holds for a while, and a failure less long.
const CHECKED: Duration = Duration::from_secs(600);
const CHECK_AGAIN: Duration = Duration::from_secs(30);
/// How long the update's service may take to say something.
const APP_STARTS: Duration = Duration::from_secs(20);
/// A finished update's result shows this long.
const RESULT: Duration = Duration::from_secs(3600);

pub struct Updates {
    core: Arc<Core>,
    releases: Releases,
    firmware: Option<Firmware>,
    /// Whether the phone's internet is used: the link follows it.
    internet: Arc<AtomicBool>,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    /// When the page last asked for the section.
    asked: Option<Instant>,
    /// And when for anything.
    seen: Option<Instant>,
    maintenance: bool,
    release: Option<Result<(Release, Standing), String>>,
    checked: Option<Instant>,
    /// When the app's update was started here, until its service says more.
    app_started: Option<SystemTime>,
    board: Option<Progress>,
}

/// What the section shows.
#[derive(Debug, Serialize)]
pub struct View {
    /// The core runs, and answers.
    pub running: bool,
    /// Off, no update can start.
    pub maintenance: bool,
    /// Why none can start now anyway.
    pub blocked: Option<String>,
    pub version: &'static str,
    /// The newest release; while there is neither it nor an error, NavBridge is
    /// asking GitHub.
    pub release: Option<ReleaseView>,
    pub release_error: Option<String>,
    pub app: Option<Progress>,
    pub board: BoardView,
}

#[derive(Debug, Serialize)]
pub struct ReleaseView {
    version: String,
    size: u64,
    /// "newer", "same" or "older" than what runs.
    standing: &'static str,
}

#[derive(Debug, Serialize)]
pub struct BoardView {
    /// The firmware it runs, while it is connected.
    pub installed: Option<String>,
    /// It waits for firmware, as after an update cut short.
    pub waits: bool,
    /// The firmware that comes with this NavBridge.
    pub firmware: Option<String>,
    pub progress: Option<Progress>,
}

impl Updates {
    pub fn new(core: Arc<Core>, releases: Releases, firmware: &Path) -> Arc<Self> {
        Arc::new(Self {
            core,
            releases,
            firmware: Firmware::at(firmware),
            internet: Arc::default(),
            state: Mutex::default(),
            changed: Condvar::new(),
        })
    }

    pub fn internet(&self) -> Arc<AtomicBool> {
        self.internet.clone()
    }

    /// Asks GitHub and switches the internet as the section opens and closes,
    /// for as long as the helper runs.
    pub fn follow(self: &Arc<Self>) {
        let updates = self.clone();
        thread::spawn(move || {
            // As a helper before this one may have left it.
            link::follow_internet(false);
            loop {
                updates.look();
                let state = updates.state.lock().unwrap();
                let _ = updates
                    .changed
                    .wait_timeout(state, Duration::from_millis(500))
                    .unwrap();
            }
        });
    }

    fn look(&self) {
        self.state.lock().unwrap().leave_after(LEFT);
        let wanted = self.notice().is_some() || self.state.lock().unwrap().open();
        if self.internet.swap(wanted, Ordering::Relaxed) != wanted {
            link::follow_internet(wanted);
        }
        let due = {
            let state = self.state.lock().unwrap();
            let after = match &state.release {
                Some(Err(_)) => CHECK_AGAIN,
                _ => CHECKED,
            };
            state.open() && state.checked.is_none_or(|at| at.elapsed() >= after)
        };
        if due {
            let found = self
                .releases
                .newest()
                .and_then(|release| self.releases.standing(&release).map(|s| (release, s)));
            let mut state = self.state.lock().unwrap();
            state.release = Some(found);
            state.checked = Some(Instant::now());
        }
    }

    /// The page asks for something, and so is still there.
    pub fn seen(&self) {
        self.state.lock().unwrap().seen = Some(Instant::now());
    }

    /// Switches maintenance mode, without which no update starts.
    pub fn maintain(&self, on: bool) -> Result<(), String> {
        if on {
            if let Some(reason) = self.core.blocks_updates() {
                return Err(reason.into());
            }
        } else if self.busy() {
            return Err("Wait until the update is done.".into());
        }
        self.state.lock().unwrap().switch(on);
        Ok(())
    }

    /// The phone's connection is gone, and with it the page.
    pub fn left(&self) {
        self.state.lock().unwrap().switch(false);
    }

    /// Why no update can start.
    fn refusal(&self) -> Option<&'static str> {
        if !self.state.lock().unwrap().maintenance {
            return Some("Turn on maintenance mode first.");
        }
        self.core.blocks_updates()
    }

    /// The page shows the section, which keeps it open.
    pub fn view(&self) -> View {
        let opened = {
            let mut state = self.state.lock().unwrap();
            let open = state.open();
            state.asked = Some(Instant::now());
            !open
        };
        if opened {
            info!("the update section is open");
            self.changed.notify_all();
        }
        self.known()
    }

    fn known(&self) -> View {
        let app = self.app();
        let state = self.state.lock().unwrap();
        let (release, release_error) = match &state.release {
            None => (None, None),
            Some(Ok((release, standing))) => {
                let release = ReleaseView {
                    version: release.version.clone(),
                    size: release.size,
                    standing: match standing {
                        Standing::Newer => "newer",
                        Standing::Same => "same",
                        Standing::Older => "older",
                    },
                };
                (Some(release), None)
            }
            Some(Err(e)) => (None, Some(e.clone())),
        };
        View {
            running: self.core.connected(),
            maintenance: state.maintenance,
            blocked: self.core.blocks_updates().map(Into::into),
            version: VERSION,
            release,
            release_error,
            app,
            board: BoardView {
                installed: self.core.board_firmware(),
                waits: board::in_bootloader(),
                firmware: self.firmware.as_ref().map(|f| f.version.clone()),
                progress: state.board.clone(),
            },
        }
    }

    /// How the app's update goes, or went.
    fn app(&self) -> Option<Progress> {
        let started = self.state.lock().unwrap().app_started;
        let last = install::last();
        app_progress(started, last, SystemTime::now())
    }

    /// Asks GitHub again.
    pub fn check(&self) {
        let mut state = self.state.lock().unwrap();
        state.release = None;
        state.checked = None;
        self.changed.notify_all();
    }

    fn busy(&self) -> bool {
        let board = self.state.lock().unwrap().board.clone();
        [self.app(), board].iter().flatten().any(Progress::running)
    }

    /// Starts the app's update, if nothing speaks against it.
    pub fn update_app(&self) -> Result<(), String> {
        if self.busy() {
            return Ok(());
        }
        if let Some(reason) = self.refusal() {
            return Err(reason.into());
        }
        install::start()?;
        info!("NavBridge's update starts");
        self.state.lock().unwrap().app_started = Some(SystemTime::now());
        Ok(())
    }

    /// Starts the board's.
    pub fn update_board(self: &Arc<Self>) -> Result<(), String> {
        if self.busy() {
            return Ok(());
        }
        if let Some(reason) = self.refusal() {
            return Err(reason.into());
        }
        let Some(firmware) = &self.firmware else {
            return Err("This NavBridge comes without firmware for the board.".into());
        };
        let version = firmware.version.clone();
        self.set_board(Progress::at(&version, Step::Installing));
        let updates = self.clone();
        thread::spawn(move || {
            let Some(firmware) = &updates.firmware else {
                return;
            };
            updates.set_board(match board::update(&updates.core, firmware) {
                Ok(()) => Progress::at(&version, Step::Done),
                Err(e) => Progress::failed(&version, e),
            });
        });
        Ok(())
    }

    fn set_board(&self, progress: Progress) {
        self.state.lock().unwrap().board = Some(progress);
    }

    /// What the car's screen says while phones are held off; none while they
    /// are not.
    pub fn notice(&self) -> Option<String> {
        let (maintenance, board) = {
            let state = self.state.lock().unwrap();
            (state.maintenance, state.board.clone())
        };
        if board.is_some_and(|board| board.running()) {
            return Some("Updating the microcontroller\nKeep the ignition on".into());
        }
        if let Some(app) = self.app().filter(Progress::running) {
            return Some(app_notice(&app));
        }
        maintenance.then(|| "Maintenance mode is on\nAndroid Auto and CarPlay are paused".into())
    }
}

impl State {
    fn open(&self) -> bool {
        self.asked.is_some_and(|asked| asked.elapsed() < OPEN)
    }

    fn switch(&mut self, on: bool) {
        if std::mem::replace(&mut self.maintenance, on) != on {
            info!(on, "maintenance mode");
        }
    }

    /// Ends maintenance mode once the page has asked for nothing for `time`.
    fn leave_after(&mut self, time: Duration) {
        if self.seen.is_none_or(|seen| seen.elapsed() >= time) {
            self.switch(false);
        }
    }
}

/// From when the update was started here and what its service last said.
fn app_progress(
    started: Option<SystemTime>,
    last: Option<(SystemTime, Progress)>,
    now: SystemTime,
) -> Option<Progress> {
    let since = |at: SystemTime| now.duration_since(at).unwrap_or_default();
    match (started, last) {
        // Nothing yet but, maybe, how the one before went.
        (Some(started), last) if last.as_ref().is_none_or(|(at, _)| *at < started) => {
            Some(if since(started) < APP_STARTS {
                Progress::at("", Step::Starting)
            } else {
                Progress::failed("", "The update did not start. Try again.")
            })
        }
        (_, Some((at, progress))) => (progress.running() || since(at) < RESULT).then_some(progress),
        (_, None) => None,
    }
}

fn app_notice(app: &Progress) -> String {
    match app.step {
        Step::Downloading => format!(
            "Downloading {}: {}%\nKeep the ignition on, and the phone near",
            app.version,
            app.percent.unwrap_or_default()
        ),
        Step::Waiting => format!("{} is ready\nIt installs once the car stops", app.version),
        Step::Checking | Step::Installing => {
            format!("Installing {}\nKeep the ignition on", app.version)
        }
        _ => "Updating NavBridge\nKeep the ignition on".into(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::backend::tests::stand_in;

    /// Updates without GitHub, which answers nothing, and without firmware.
    pub(crate) fn none() -> Arc<Updates> {
        let releases = Releases::new(Some("http://127.0.0.1:1".into()));
        Updates::new(stand_in(), releases, Path::new("/none"))
    }

    #[test]
    fn phones_are_held_off_in_maintenance_mode_and_while_an_update_goes_on() {
        let updates = none();
        updates.seen();
        // Looking at the section changes nothing for them.
        assert!(!updates.view().maintenance);
        assert_eq!(updates.notice(), None);
        updates.maintain(true).unwrap();
        assert!(updates.view().maintenance);
        assert!(updates.notice().unwrap().contains("paused"));
        updates.set_board(Progress::at("v1", Step::Installing));
        assert!(updates.notice().unwrap().contains("microcontroller"));
        assert!(updates.maintain(false).unwrap_err().contains("Wait"));
        // Off as the phone goes away, but the update goes on.
        updates.left();
        assert!(updates.notice().unwrap().contains("microcontroller"));
        updates.set_board(Progress::at("v1", Step::Done));
        assert_eq!(updates.notice(), None);
    }

    #[test]
    fn maintenance_mode_ends_with_the_page_and_does_not_come_back() {
        let updates = none();
        updates.seen();
        updates.maintain(true).unwrap();
        updates.look();
        assert!(updates.view().maintenance);
        updates.state.lock().unwrap().leave_after(Duration::ZERO);
        updates.seen();
        assert!(!updates.view().maintenance);
    }

    #[test]
    fn github_is_asked_while_the_section_is_open_and_a_failure_says_why() {
        let updates = none();
        updates.look();
        assert!(updates.state.lock().unwrap().release.is_none());
        let view = updates.view();
        assert!(view.release.is_none() && view.release_error.is_none());
        updates.look();
        let view = updates.view();
        assert!(view.release_error.unwrap().contains("internet"));
        updates.check();
        assert!(updates.view().release_error.is_none());
    }

    #[test]
    fn an_update_needs_what_it_brings() {
        let updates = none();
        assert!(updates.update_board().unwrap_err().contains("maintenance"));
        assert!(updates.update_app().unwrap_err().contains("maintenance"));
        updates.maintain(true).unwrap();
        assert!(updates.update_board().unwrap_err().contains("firmware"));
        assert!(!updates.busy());
    }

    #[test]
    fn the_apps_update_shows_from_its_start_to_its_result() {
        let now = SystemTime::now();
        let ago = |seconds| now - Duration::from_secs(seconds);
        let step = |started, last| app_progress(started, last, now).map(|p| p.step);
        let done = |at| Some((at, Progress::at("v1", Step::Done)));
        let loading = |at| Some((at, Progress::at("v2", Step::Downloading)));
        assert_eq!(step(None, None), None);
        assert_eq!(step(Some(ago(1)), None), Some(Step::Starting));
        assert_eq!(step(Some(ago(60)), None), Some(Step::Failed));
        // The one before does not count.
        assert_eq!(step(Some(ago(1)), done(ago(100))), Some(Step::Starting));
        assert_eq!(step(Some(ago(9)), loading(ago(1))), Some(Step::Downloading));
        // As the helper starts anew, with the update.
        assert_eq!(step(None, loading(ago(5000))), Some(Step::Downloading));
        assert_eq!(step(None, done(ago(100))), Some(Step::Done));
        assert_eq!(step(None, done(ago(5000))), None);
    }
}
