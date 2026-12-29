mod config;
mod ipc;
mod menu;
mod services;
mod settings;

use std::env;
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use config::{CoreConfig, IbusConfig};
use ipc::IpcServer;
use navbridge_common::{
    camera_frame_path, video_frame_path, AppSnapshot, Changer, ClientCommand, PhonesSnapshot,
    ProjectionEvent, ReverseView, ServerEvent, WebPage, WEB_PAGE_TIME,
};
use services::android_auto::{CarBluetooth, ProjectionService};
use services::audio::calls::{CallService, CallVolume};
use services::audio::Input;
use services::bluetooth::BluetoothService;
use services::camera::{CameraConfig, CameraService};
use services::carplay::audio::Devices;
use services::carplay::location::Location;
use services::carplay::Accessory;
use services::gnss::GnssService;
use services::ibus::IbusService;
use services::system::SystemService;
use services::wifi::WifiService;
use settings::{Settings, Unsaved};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .compact()
        .init();

    if let Err(err) = run() {
        eprintln!("navbridge-core: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args = parse_args()?;
    let config = CoreConfig::load(&args.config)?;
    // Before any thread starts, so that every thread inherits the blocked signals.
    let stop = stop_requests()?;
    let settings = Arc::new(Settings::load(args.settings.as_deref())?);
    let saved = settings.saved();
    let mut server = IpcServer::bind(&config.socket_path, saved.effective_dpi())?;
    server.set_aspect_ratio(saved.aspect_ratio.unwrap_or_default());
    // Before anything plays: the codec's input starts only then.
    let _input = config
        .audio
        .enabled
        .then(|| Input::start(&config.audio.capture_device));
    let system = SystemService::start(config.audio.clone(), settings.clone());
    let wifi = WifiService::start(args.wireless, settings.clone(), config.wireless.clone());
    // Wireless CarPlay starts over Bluetooth, which sends the iPhone to the
    // car's receiver on the hotspot. The car's long-term key is kept beside
    // settings.toml.
    // The call volume last chosen, which the hands-free calls and CarPlay's
    // play at.
    let call_volume = CallVolume::new(saved.call_volume_db);
    let carplay_key = args
        .settings
        .clone()
        .unwrap_or_else(|| PathBuf::from(settings::PATH))
        .with_file_name("carplay-key.json");
    let carplay = config.carplay.enabled.then(|| {
        // The iPhone's sound plays where Android Auto's does, and the car's
        // microphone is the same.
        let sound = config.audio.enabled.then(|| Devices {
            playback: config.audio.playback_device.clone(),
            capture: config.audio.capture_device.clone(),
            call_volume: call_volume.clone(),
        });
        Arc::new(Accessory::new(
            config.carplay.clone(),
            sound,
            wifi.watch().unit_name(),
            &carplay_key,
        ))
    });
    // Sends phones to the hotspot; up while wireless mode is on.
    let bluetooth = BluetoothService::start(
        wifi.watch(),
        saved.default_phone.clone(),
        carplay.clone(),
        carplay_key,
    );
    let projection = ProjectionService::start(
        config.android_auto.clone(),
        config.audio.clone(),
        video_frame_path(&config.socket_path),
        settings.clone(),
        wifi.state().enabled,
        // Asked of BlueZ directly, as the Bluetooth service registers there.
        CarBluetooth {
            hands_free_address: services::bluetooth::hands_free_address,
            paired: services::bluetooth::paired,
            connect_hands_free: services::bluetooth::connect_hands_free,
        },
    )?;
    // The iPhone's screen shows in the projection's view.
    if let Some(carplay) = &carplay {
        carplay.show_on(projection.screen());
    }
    // While a receiver is connected, the phone gets the car's position:
    // Android Auto's as fixes, an iPhone as the receiver's NMEA sentences.
    let to_projection = projection.gnss_input();
    let location = carplay.as_ref().map(|carplay| carplay.location.clone());
    let to_carplay = location.clone();
    // settings.toml's gnss_rate_hz, set again whenever the receiver comes.
    let gnss = GnssService::start(location.is_some(), saved.gnss_rate_hz, move |update| {
        if let Some(location) = &to_carplay {
            location.update(&update);
        }
        to_projection(update)
    });
    // settings.toml's auto_switch: NavBridge's picture once the board's port
    // opens, rather than the navigation's it starts on.
    let ibus = IbusService::start(IbusConfig {
        auto_switch: saved.auto_switch,
        ..config.ibus.clone()
    });
    // settings.toml's reverse_view: in reverse, the camera streams, or the
    // PDC is asked for its distances, only for the view chosen.
    ibus.set_pdc(saved.reverse_view == ReverseView::Pdc);
    // While bluez-alsa takes a phone's calls, they play in the car, at the
    // call volume last chosen.
    let calls = config
        .audio
        .enabled
        .then(|| CallService::start(config.audio.clone(), call_volume));
    let mut core = Core {
        camera: None,
        calls,
        ibus,
        gnss,
        projection,
        bluetooth,
        board_phones: menu::BoardPhones::default(),
        wifi,
        system,
        settings,
        camera_config: config.camera.clone(),
        camera_frames: camera_frame_path(&config.socket_path),
        call_volume: Unsaved::default(),
        car_clock: config.ibus.enabled && config.ibus.set_car_clock,
        powering_off: false,
        location,
        web_page: None,
        hold: None,
        held: false,
    };
    core.camera = core.start_camera(saved.reverse_view);

    // The DPI by settings.toml's UI size, and its codec. The UI's size is logged
    // if it asks for frames at another size than the panel's.
    let media = core.projection.snapshot();
    info!(
        media = "800x480",
        dpi = media.dpi,
        codec = ?media.codec,
        "NavBridge core started"
    );
    if let Some(address) = config.android_auto.head_unit_server {
        info!(%address, "while no phone is on USB, the phone's head unit server is tried");
    }

    let interval = Duration::from_millis(config.snapshot_interval_ms.clamp(100, 5_000));
    let mut next_snapshot = Instant::now();
    loop {
        server.accept_pending();

        for command in server.read_commands() {
            if shows_at_once(&command) {
                next_snapshot = Instant::now();
            }
            core.command(command, &mut server);
        }

        for event in core.projection.take_events() {
            // The phone's exit, or CarPlay's car-maker button: the factory
            // navigation's picture, while the UI gives the phone its screen
            // back, ready for the next switch to NavBridge. With a real CD
            // changer, the UI's own menu is the car's screen: the UI shows it.
            if event == ProjectionEvent::RequestHostUi {
                info!("the phone asks for the car's own screen");
                if core.ibus.snapshot().changer != Some(Changer::Real) {
                    core.ibus.show_navigation();
                }
            }
            server.broadcast_event(ServerEvent::ProjectionEvent { event });
        }
        let heard = core.ibus.take();
        // A changed reading shows at once, not at the next snapshot, as does
        // a setting changed in the CD changer menu.
        if heard.changed {
            next_snapshot = Instant::now();
        }
        for request in heard.menu {
            if core.menu(request, &mut server) {
                next_snapshot = Instant::now();
            }
        }

        if Instant::now() >= next_snapshot {
            server.broadcast_snapshot(core.snapshot());
            next_snapshot = Instant::now() + interval;
        }
        for input in heard.inputs {
            server.broadcast_event(ServerEvent::Input {
                action: input.action,
                pressed: input.pressed,
            });
        }
        server.flush_pending();
        let stopping = (&stop).read(&mut [0]).is_ok();
        // Rather than run on without video or phones: exit with an error, and
        // systemd starts the core again.
        let failure = core.projection.failure().filter(|_| !stopping);
        let ending = stopping || failure.is_some();
        core.keep_call_volume(ending);
        if ending {
            break match failure {
                Some(reason) => Err(format!("Android Auto stopped: {reason}").into()),
                // Dropping the services closes the phone's session and stops
                // their threads.
                None => Ok(()),
            };
        }
        // Sleep until a client, the phone, a stop request, the next snapshot
        // or a call volume to keep needs attention, so a command is forwarded
        // the moment it arrives.
        let wake = core
            .call_volume
            .due()
            .map_or(next_snapshot, |due| due.min(next_snapshot));
        server.wait(
            &[
                core.projection.event_fd(),
                core.ibus.event_fd(),
                stop.as_fd(),
            ],
            wake.saturating_duration_since(Instant::now()),
        );
    }
}

/// The services the core runs, and what it keeps for them from one command
/// to the next. They stop in the order listed, the reverse of the order they
/// start in: the phone's session ends before the Wi-Fi goes back to the home
/// network.
struct Core {
    /// The reverse camera, while the reverse view is the camera.
    camera: Option<CameraService>,
    calls: Option<CallService>,
    ibus: IbusService,
    gnss: GnssService,
    projection: ProjectionService,
    bluetooth: BluetoothService,
    board_phones: menu::BoardPhones,
    wifi: WifiService,
    system: SystemService,
    /// settings.toml, which a choice in the CD changer menu writes again.
    settings: Arc<Settings>,
    camera_config: CameraConfig,
    camera_frames: PathBuf,
    /// The call volume until it is kept: a held key steps it many times a
    /// second, and one write keeps where it ends.
    call_volume: Unsaved<i8>,
    /// The car's clock is to be set from the Pi's, once the Pi's clock is
    /// synchronized and the board can: once a start.
    car_clock: bool,
    /// The ignition is off: the Pi is shutting down.
    powering_off: bool,
    /// The car's position for CarPlay's iPhones, with CarPlay on: it takes
    /// the I-Bus's speed too.
    location: Option<Location>,
    /// The settings page that navbridge-helper serves, and when it last said
    /// so.
    web_page: Option<(WebPage, Instant)>,
    /// What the car's screen says while maintenance holds phones off, and when
    /// navbridge-helper last said so.
    hold: Option<(String, Instant)>,
    /// Phones are held off now.
    held: bool,
}

impl Core {
    /// The camera for the reverse view, while it is the camera: it streams in
    /// reverse, its frames at the UI's size, as the projection's are.
    fn start_camera(&self, view: ReverseView) -> Option<CameraService> {
        (view == ReverseView::Camera).then(|| {
            CameraService::start(
                self.camera_config.clone(),
                self.camera_frames.clone(),
                self.projection.frame_size(),
            )
        })
    }

    /// Carries out a command from the UI: input for the phone, what the UI
    /// needs to show it, and a choice in its own menu.
    fn command(&mut self, command: ClientCommand, server: &mut IpcServer) {
        match command {
            ClientCommand::Hello { client } => info!(%client, "IPC hello"),
            // The size the UI shows projection frames at.
            ClientCommand::SetFrameSize { width, height } => {
                self.projection.set_frame_size(width, height)
            }
            ClientCommand::RequestSnapshot => {}
            ClientCommand::SetNightMode { enabled } => self.projection.set_night_mode(enabled),
            ClientCommand::SetParkingBrake { engaged } => {
                self.projection.set_parking_brake(engaged)
            }
            ClientCommand::ResumeProjection => self.projection.resume_session(),
            ClientCommand::NavigationInput { key, pressed } => {
                self.projection.navigation_input(key, pressed)
            }
            ClientCommand::Touch { kind, x, y } => self.projection.touch(kind, x, y),
            ClientCommand::PhoneAction { action } => self.projection.phone_action(action),
            ClientCommand::Choose { choice } => self.choose(choice, server),
            ClientCommand::ListPhones => self.bluetooth.list_phones(),
            ClientCommand::ListSettings => self.list_settings(server),
            ClientCommand::Set { key, value } => self.set_from_page(&key, &value, server),
            ClientCommand::ShowWebPage { page } => {
                self.web_page = page.map(|page| (page, Instant::now()))
            }
            ClientCommand::HoldPhones { notice } => {
                self.hold = notice.map(|notice| (notice, Instant::now()));
                self.hold_phones();
            }
            ClientCommand::StartBootloader => self.ibus.start_bootloader(),
        }
    }

    /// What the car's screen says while maintenance holds phones off.
    fn updating(&self) -> Option<&str> {
        self.hold
            .as_ref()
            .filter(|(_, told)| told.elapsed() < WEB_PAGE_TIME)
            .map(|(notice, _)| notice.as_str())
    }

    /// Ends phones' sessions, on USB and wireless, and starts none while
    /// maintenance holds them off. Their Bluetooth stays connected, as the
    /// page needs it, and so does the hotspot.
    fn hold_phones(&mut self) {
        let hold = self.updating().is_some();
        if std::mem::replace(&mut self.held, hold) == hold {
            return;
        }
        if hold {
            info!("Android Auto and CarPlay stop for maintenance");
        } else {
            info!("Android Auto and CarPlay may start again");
        }
        self.projection.hold(hold);
        self.follow_wireless();
    }

    /// Wireless Android Auto and CarPlay follow the Wi-Fi's mode, except
    /// during maintenance.
    fn follow_wireless(&self) {
        let wireless = self.wifi.state();
        let enabled = wireless.enabled && !self.held;
        self.projection.set_wireless(enabled);
        let phone = self.projection.snapshot();
        self.bluetooth.update(
            enabled,
            wireless.hotspot,
            phone.phone_connected || phone.streaming,
        );
    }

    /// Gives the car's clock the Pi's local time, once, as soon as the Pi's
    /// clock is synchronized and the board is connected with `clock`: a Pi
    /// that started with the wrong time does not pass it on.
    fn set_car_clock(&mut self) {
        if self.car_clock && navbridge_common::clock_synced() && self.ibus.set_car_clock() {
            self.car_clock = false;
        }
    }

    /// Brings the services up to date with one another, then what the UI
    /// shows.
    fn snapshot(&mut self) -> AppSnapshot {
        let phone = self.projection.snapshot();
        let wireless = self.wifi.state();
        let session = phone.phone_connected || phone.streaming;
        self.hold_phones();
        self.bluetooth
            .update(wireless.enabled && !self.held, wireless.hotspot, session);
        let vehicle = self.ibus.snapshot();
        self.projection.set_vehicle(&vehicle);
        if let Some(location) = &self.location {
            location.set_vehicle(&vehicle);
        }
        // A change of gear makes a snapshot at once, so the camera starts
        // within a picture or two.
        if let Some(camera) = &self.camera {
            camera.set_reverse(vehicle.reverse == Some(true));
        }
        // The ignition off (for long enough): the Pi shuts down, which stops
        // this core first.
        if !self.powering_off && self.ibus.shutdown_due() {
            self.powering_off = true;
            info!("shutting the Pi down: the ignition is off");
            if let Err(e) = services::power::power_off() {
                warn!(%e, "could not shut the Pi down");
            }
        }
        self.set_car_clock();
        let saved = self.settings.saved();
        AppSnapshot {
            projection: phone,
            vehicle,
            theme: saved.theme,
            reverse_view: saved.reverse_view,
            car_model: saved.car_model,
            camera: self.camera.as_ref().map(CameraService::state),
            phones: PhonesSnapshot {
                paired: self.bluetooth.phones().into_iter().take(4).collect(),
                pairing_left: self.bluetooth.pairing_left(),
                wireless: wireless.enabled,
                password: wireless.password,
                preferred: saved
                    .default_phone
                    .as_deref()
                    .map(services::bluetooth::phone_id),
            },
            web_page: self
                .web_page
                .as_ref()
                .filter(|(_, told)| told.elapsed() < WEB_PAGE_TIME)
                .map(|(page, _)| page.clone()),
            updating: self.updating().map(Into::into),
        }
    }

    /// Keeps the call volume once it has settled, and as the core stops,
    /// settled or not.
    fn keep_call_volume(&mut self, stopping: bool) {
        let db = if stopping {
            self.call_volume.take()
        } else {
            self.call_volume.settled(Instant::now())
        };
        if let Some(db) = db {
            self.settings.update(|saved| saved.call_volume_db = db);
        }
    }
}

/// Whether the UI gets a snapshot as soon as a command is carried out, rather
/// than at the next one: when it asks for one, or a choice may change it.
fn shows_at_once(command: &ClientCommand) -> bool {
    matches!(
        command,
        ClientCommand::RequestSnapshot
            | ClientCommand::Choose { .. }
            | ClientCommand::Set { .. }
            | ClientCommand::ShowWebPage { .. }
            | ClientCommand::HoldPhones { .. }
    )
}

/// SIGTERM or SIGINT makes the returned socket readable instead of killing the
/// process, so the phone's session can be closed first; a second signal exits
/// at once. Call before spawning threads, so that they inherit the blocked set.
fn stop_requests() -> io::Result<UnixStream> {
    let (requests, notify) = UnixStream::pair()?;
    requests.set_nonblocking(true)?;
    // SAFETY: builds a local signal set and blocks it for this thread.
    let signals = unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::sigaddset(&mut set, libc::SIGINT);
        let error = libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error));
        }
        set
    };
    thread::Builder::new()
        .name("stop-signals".into())
        .spawn(move || {
            let mut signal = 0;
            // SAFETY: waits on the valid set built above.
            unsafe { libc::sigwait(&signals, &mut signal) };
            info!(signal, "stopping NavBridge core");
            let _ = (&notify).write_all(&[1]);
            // SAFETY: as above.
            unsafe { libc::sigwait(&signals, &mut signal) };
            std::process::exit(128 + signal);
        })?;
    Ok(requests)
}

struct Args {
    config: PathBuf,
    settings: Option<PathBuf>,
    /// Start with wireless Android Auto on, whatever the saved choice.
    wireless: bool,
}

fn parse_args() -> Result<Args, Box<dyn std::error::Error>> {
    let mut config = PathBuf::from("config/core.toml");
    let mut settings = None;
    let mut wireless = false;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => config = PathBuf::from(args.next().ok_or("--config needs a path")?),
            "--settings" => {
                settings = Some(PathBuf::from(args.next().ok_or("--settings needs a path")?))
            }
            "--wireless" => wireless = true,
            "-h" | "--help" => {
                println!(
                    "NavBridge Core\n\nUsage: navbridge-core [--config PATH] [--settings PATH] [--wireless]\n\n  --wireless  start with wireless Android Auto on (the hotspot replaces the home Wi-Fi)\n\nMedia session: 800x480; DPI from settings.toml's ui_size (default 160), codec from its video_codec (h264, h265 or auto; default auto)"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}").into()),
        }
    }
    Ok(Args {
        config,
        settings,
        wireless,
    })
}
