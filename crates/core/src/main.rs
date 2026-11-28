mod config;
mod ipc;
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
    camera_frame_path, video_frame_path, AppSnapshot, ClientCommand, ReverseView, ServerEvent,
};
use services::android_auto::{CarBluetooth, ProjectionService};
use services::audio::calls::CallService;
use services::audio::mixer::Gain;
use services::bluetooth::BluetoothService;
use services::camera::{CameraConfig, CameraService};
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
    let mut server = IpcServer::bind(&config.socket_path, config.projection.dpi)?;
    // Choices made in Settings, which survive a restart: read from the file
    // once, here, then kept by `settings`, which writes each change.
    let settings = Arc::new(Settings::new(settings::PATH));
    let saved = settings.saved();
    server.set_aspect_ratio(saved.aspect_ratio);
    let system = SystemService::start(config.audio.clone(), settings.clone());
    let wifi = WifiService::start(args.wireless, settings.clone(), config.wireless.clone());
    // Sends phones to the hotspot; up while wireless mode is on.
    let bluetooth = BluetoothService::start(wifi.watch(), saved.default_phone.clone());
    let projection = ProjectionService::start(
        config.android_auto.clone(),
        config.audio.clone(),
        video_frame_path(&config.socket_path),
        settings.clone(),
        // Asked of BlueZ directly, as the Bluetooth service registers there.
        CarBluetooth {
            hands_free_address: services::bluetooth::hands_free_address,
            paired: services::bluetooth::paired,
            connect_hands_free: services::bluetooth::connect_hands_free,
        },
    )?;
    // While a receiver is connected, the phone gets the car's position.
    let gnss = GnssService::start(projection.gnss_input());
    // Settings' Automatic switch: NavBridge's picture once the board's port
    // opens, rather than the navigation's it starts on.
    let ibus = IbusService::start(IbusConfig {
        auto_switch: saved.auto_switch,
        ..config.ibus.clone()
    });
    // Settings' Reverse: in reverse, the camera streams, or the PDC is asked
    // for its distances, only for the view chosen.
    ibus.set_pdc(saved.reverse_view == ReverseView::Pdc);
    // While bluez-alsa takes a phone's calls, they play in the car, at the
    // call volume Settings last chose.
    let calls = config
        .audio
        .enabled
        .then(|| CallService::start(config.audio.clone(), saved.call_volume_db));
    let mut core = Core {
        camera: None,
        calls,
        ibus,
        gnss,
        projection,
        bluetooth,
        wifi,
        system,
        settings,
        camera_config: config.camera.clone(),
        camera_frames: camera_frame_path(&config.socket_path),
        call_volume: Unsaved::default(),
        powering_off: false,
    };
    core.camera = core.start_camera(saved.reverse_view);

    // The DPI and codec as Settings left them, else core.toml's. The UI's size
    // is logged if it asks for frames at another size than the panel's.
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
            server.broadcast_event(ServerEvent::ProjectionEvent { event });
        }
        let heard = core.ibus.take();
        for input in heard.inputs {
            server.broadcast_event(ServerEvent::Input {
                action: input.action,
                pressed: input.pressed,
            });
        }
        // A changed reading shows at once, not at the next snapshot.
        if heard.changed {
            next_snapshot = Instant::now();
        }

        if Instant::now() >= next_snapshot {
            server.broadcast_snapshot(core.snapshot());
            next_snapshot = Instant::now() + interval;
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
    /// The reverse camera, while Settings' Reverse is Camera.
    camera: Option<CameraService>,
    calls: Option<CallService>,
    ibus: IbusService,
    gnss: GnssService,
    projection: ProjectionService,
    bluetooth: BluetoothService,
    wifi: WifiService,
    system: SystemService,
    /// The choices made in Settings, which each change writes to the file.
    settings: Arc<Settings>,
    camera_config: CameraConfig,
    camera_frames: PathBuf,
    /// The call volume until it is kept: a held key steps it many times a
    /// second, and one write keeps where it ends.
    call_volume: Unsaved<i8>,
    /// The ignition is off: the Pi is shutting down.
    powering_off: bool,
}

impl Core {
    /// The camera for Settings' Reverse, while it is Camera: it streams in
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

    /// Carries out a command from the UI. Which ones send a snapshot at once
    /// is `shows_at_once`'s to say.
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
            ClientCommand::HideProjection => self.projection.hide_session(),
            ClientCommand::ResumeProjection => self.projection.resume_session(),
            ClientCommand::NavigationInput { key, pressed } => {
                self.projection.navigation_input(key, pressed)
            }
            ClientCommand::Touch { kind, x, y } => self.projection.touch(kind, x, y),
            ClientCommand::PhoneAction { action } => self.projection.phone_action(action),
            // The choice shows at once; the Wi-Fi follows.
            ClientCommand::SetWireless { enabled } => self.wifi.set_enabled(enabled),
            ClientCommand::ShowWifiPassword { show } => self.wifi.show_password(show),
            ClientCommand::SetDpi { dpi } => {
                if (1..=1000).contains(&dpi) {
                    info!(dpi, "projection DPI for the next phone");
                    self.projection.set_dpi(dpi);
                }
            }
            ClientCommand::SetVideoCodec { codec } => {
                info!(?codec, "projection codec for the next phone");
                self.projection.set_codec(codec);
            }
            ClientCommand::SetVolume { percent } => self.system.set_gain(Gain::Speaker, percent),
            ClientCommand::SetMicrophone { percent } => {
                self.system.set_gain(Gain::Microphone, percent)
            }
            ClientCommand::SetCallVolume { db } => {
                if let Some(calls) = &self.calls {
                    let db = calls.set_volume(db);
                    info!(db, "call volume");
                    self.call_volume.set(db, Instant::now());
                }
            }
            ClientCommand::SetTheme { theme } => {
                info!(?theme, "UI theme");
                self.settings.update(|saved| saved.theme = theme);
            }
            // Only a synchronized clock goes to the car, so that a Pi that
            // started with the wrong time does not pass it on.
            ClientCommand::SetCarClock => {
                if !navbridge_common::clock_synced() {
                    warn!("the Pi's clock is not synchronized: the car's clock stays as it is");
                } else if !self.ibus.set_car_clock() {
                    warn!("the board is not connected: the car's clock stays as it is");
                }
            }
            ClientCommand::SetCarModel { model } => {
                info!(?model, "the car the PDC's page draws");
                self.settings.update(|saved| saved.car_model = model);
            }
            // The camera starts or stops with its view, at once.
            ClientCommand::SetReverseView { view } => {
                info!(?view, "the screen in reverse");
                self.settings.update(|saved| saved.reverse_view = view);
                self.ibus.set_pdc(view == ReverseView::Pdc);
                if (view == ReverseView::Camera) != self.camera.is_some() {
                    self.camera = self.start_camera(view);
                }
            }
            // For the next start: the picture shown now stays.
            ClientCommand::SetAutoSwitch { enabled } => {
                info!(enabled, "automatic switch to NavBridge's picture at start");
                self.settings.update(|saved| saved.auto_switch = enabled);
            }
            // Kept, and told to a UI that connects later; the UI has already
            // asked for its frames in this shape.
            ClientCommand::SetAspectRatio { aspect_ratio } => {
                info!(?aspect_ratio, "UI aspect ratio");
                self.settings
                    .update(|saved| saved.aspect_ratio = Some(aspect_ratio));
                server.set_aspect_ratio(Some(aspect_ratio));
            }
            ClientCommand::StartPairing => self.bluetooth.start_pairing(),
            ClientCommand::StopPairing => self.bluetooth.stop_pairing(),
            ClientCommand::ConfirmPairing { accept } => self.bluetooth.confirm(accept),
            ClientCommand::SetDefaultPhone { address } => {
                info!(phone = ?address, "default phone for wireless Android Auto");
                self.bluetooth.set_default_phone(address.clone());
                self.settings.update(|saved| saved.default_phone = address);
            }
            // Only a wireless session ends; a phone on USB stays.
            ClientCommand::DisconnectPhone => {
                if self.projection.snapshot().wireless {
                    self.bluetooth.disconnect();
                    self.projection.disconnect_wireless();
                }
            }
            ClientCommand::ConnectPhone => self.bluetooth.connect(),
        }
    }

    /// Brings the services up to date with one another, then what they all
    /// report, for the UI.
    fn snapshot(&mut self) -> AppSnapshot {
        let phone = self.projection.snapshot();
        let wireless = self.wifi.snapshot();
        let session = phone.phone_connected || phone.streaming;
        self.bluetooth
            .update(wireless.enabled, wireless.hotspot, session);
        let vehicle = self.ibus.snapshot();
        self.projection.set_vehicle(&vehicle);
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
        let mut system = self.system.snapshot();
        system.audio.call_volume_db = self.calls.as_ref().map(|calls| calls.volume());
        let saved = self.settings.saved();
        AppSnapshot {
            gnss: self.gnss.snapshot(),
            usb: self.projection.usb_snapshot(),
            projection: phone,
            system,
            wireless,
            bluetooth: self.bluetooth.snapshot(),
            vehicle,
            theme: saved.theme,
            auto_switch: saved.auto_switch,
            clock_synced: navbridge_common::clock_synced(),
            reverse_view: saved.reverse_view,
            car_model: saved.car_model,
            camera: self.camera.as_ref().map(CameraService::state),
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

/// Whether the UI gets a snapshot as soon as a command is carried out, to
/// show what it changed, rather than at the next one.
fn shows_at_once(command: &ClientCommand) -> bool {
    !matches!(
        command,
        ClientCommand::Hello { .. }
            | ClientCommand::SetFrameSize { .. }
            | ClientCommand::SetNightMode { .. }
            | ClientCommand::SetParkingBrake { .. }
            | ClientCommand::HideProjection
            | ClientCommand::ResumeProjection
            | ClientCommand::NavigationInput { .. }
            | ClientCommand::Touch { .. }
            | ClientCommand::PhoneAction { .. }
            | ClientCommand::SetVolume { .. }
            | ClientCommand::SetMicrophone { .. }
            | ClientCommand::SetCarClock
            | ClientCommand::SetAspectRatio { .. }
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
    /// Start with wireless Android Auto on, whatever the saved choice.
    wireless: bool,
}

fn parse_args() -> Result<Args, Box<dyn std::error::Error>> {
    let mut config = PathBuf::from("config/core.toml");
    let mut wireless = false;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => config = PathBuf::from(args.next().ok_or("--config needs a path")?),
            "--wireless" => wireless = true,
            "-h" | "--help" => {
                println!(
                    "NavBridge Core\n\nUsage: navbridge-core [--config PATH] [--wireless]\n\n  --wireless  start with wireless Android Auto on (the hotspot replaces the home Wi-Fi)\n\nMedia session: 800x480; DPI from projection.dpi (default 160), codec from projection.codec (default h264)"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}").into()),
        }
    }
    Ok(Args { config, wireless })
}
