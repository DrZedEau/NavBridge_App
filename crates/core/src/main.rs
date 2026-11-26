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
use services::audio::mixer::Gain;
use services::camera::CameraService;
use services::system::SystemService;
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
    // Choices made in Settings, which survive a restart.
    let settings = Arc::new(Settings::new(settings::PATH));
    server.set_aspect_ratio(settings.load().aspect_ratio);
    let system = SystemService::start(config.audio.clone(), settings.clone());
    // Started first, so it stops last: a phone's session ends before the
    // Wi-Fi goes back to the home network.
    let wifi = services::wifi::WifiService::start(
        args.wireless,
        settings.clone(),
        config.wireless.clone(),
    );
    // Sends phones to the hotspot; up while wireless mode is on.
    let bluetooth =
        services::bluetooth::BluetoothService::start(wifi.watch(), settings.load().default_phone);
    let projection = ProjectionService::start(
        config.android_auto.clone(),
        config.audio.clone(),
        video_frame_path(&config.socket_path),
        settings.clone(),
        // Asked of BlueZ directly, as the Bluetooth service registers there.
        CarBluetooth {
            hands_free_address: services::bluetooth::hands_free_address,
            paired: services::bluetooth::paired,
        },
    )?;
    // While a receiver is connected, the phone gets the car's position.
    let gnss = services::gnss::GnssService::start(projection.gnss_input());
    // Settings' Automatic switch: NavBridge's picture once the board's port
    // opens, rather than the navigation's it starts on.
    let mut auto_switch = settings.load().auto_switch;
    let ibus = services::ibus::IbusService::start(IbusConfig {
        auto_switch,
        ..config.ibus.clone()
    });
    // Settings' Reverse: in reverse, the camera streams, or the PDC is asked
    // for its distances, only for the view chosen. The camera's frames follow
    // the UI's size, as the projection's do.
    let mut reverse_view = settings.load().reverse_view;
    // Settings' Car, which the PDC's page draws.
    let mut car_model = settings.load().car_model;
    ibus.set_pdc(reverse_view == ReverseView::Pdc);
    let camera_frames = camera_frame_path(&config.socket_path);
    let start_camera = |view: ReverseView| {
        (view == ReverseView::Camera).then(|| {
            CameraService::start(
                config.camera.clone(),
                camera_frames.clone(),
                projection.frame_size(),
            )
        })
    };
    let mut camera = start_camera(reverse_view);
    // While bluez-alsa takes a phone's calls, they play in the car, at the
    // call volume Settings last chose.
    let calls = config.audio.enabled.then(|| {
        services::audio::calls::CallService::start(
            config.audio.clone(),
            settings.load().call_volume_db,
        )
    });

    // The DPI and codec as Settings left them, else core.toml's. The UI's size
    // is logged if it asks for frames at another size than the panel's.
    let media = projection.snapshot();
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
    let mut powering_off = false;
    let mut theme = settings.load().theme;
    // The call volume until it is kept: a held key steps it many times a
    // second, and one write keeps where it ends.
    let mut call_volume = Unsaved::default();
    let keep_call_volume = |db: i8| settings.update(|saved| saved.call_volume_db = db);
    loop {
        server.accept_pending();

        for command in server.read_commands() {
            match command {
                ClientCommand::Hello { client } => info!(%client, "IPC hello"),
                // The size the UI shows projection frames at.
                ClientCommand::SetFrameSize { width, height } => {
                    projection.set_frame_size(width, height)
                }
                ClientCommand::RequestSnapshot => next_snapshot = Instant::now(),
                ClientCommand::SetNightMode { enabled } => projection.set_night_mode(enabled),
                ClientCommand::SetParkingBrake { engaged } => projection.set_parking_brake(engaged),
                ClientCommand::HideProjection => projection.hide_session(),
                ClientCommand::ResumeProjection => projection.resume_session(),
                ClientCommand::NavigationInput { key, pressed } => {
                    projection.navigation_input(key, pressed)
                }
                ClientCommand::Touch { kind, x, y } => projection.touch(kind, x, y),
                ClientCommand::PhoneAction { action } => projection.phone_action(action),
                ClientCommand::SetWireless { enabled } => {
                    wifi.set_enabled(enabled);
                    // Show the choice at once; the Wi-Fi follows.
                    next_snapshot = Instant::now();
                }
                ClientCommand::SetDpi { dpi } => {
                    if (1..=1000).contains(&dpi) {
                        info!(dpi, "projection DPI for the next phone");
                        projection.set_dpi(dpi);
                    }
                    next_snapshot = Instant::now();
                }
                ClientCommand::SetVideoCodec { codec } => {
                    info!(?codec, "projection codec for the next phone");
                    projection.set_codec(codec);
                    next_snapshot = Instant::now();
                }
                ClientCommand::SetVolume { percent } => system.set_gain(Gain::Speaker, percent),
                ClientCommand::SetMicrophone { percent } => {
                    system.set_gain(Gain::Microphone, percent)
                }
                ClientCommand::SetCallVolume { db } => {
                    if let Some(calls) = &calls {
                        let db = calls.set_volume(db);
                        info!(db, "call volume");
                        call_volume.set(db, Instant::now());
                    }
                    next_snapshot = Instant::now();
                }
                ClientCommand::SetTheme { theme: chosen } => {
                    info!(theme = ?chosen, "UI theme");
                    theme = chosen;
                    settings.update(|saved| saved.theme = chosen);
                    next_snapshot = Instant::now();
                }
                // Only a synchronized clock goes to the car, so that a Pi
                // that started with the wrong time does not pass it on.
                ClientCommand::SetCarClock => {
                    if !navbridge_common::clock_synced() {
                        warn!("the Pi's clock is not synchronized: the car's clock stays as it is");
                    } else if !ibus.set_car_clock() {
                        warn!("the board is not connected: the car's clock stays as it is");
                    }
                }
                ClientCommand::SetCarModel { model } => {
                    info!(?model, "the car the PDC's page draws");
                    car_model = model;
                    settings.update(|saved| saved.car_model = model);
                    next_snapshot = Instant::now();
                }
                // The camera starts or stops with its view, at once.
                ClientCommand::SetReverseView { view } => {
                    info!(?view, "the screen in reverse");
                    reverse_view = view;
                    settings.update(|saved| saved.reverse_view = view);
                    ibus.set_pdc(view == ReverseView::Pdc);
                    if (view == ReverseView::Camera) != camera.is_some() {
                        camera = start_camera(view);
                    }
                    next_snapshot = Instant::now();
                }
                // For the next start: the picture shown now stays.
                ClientCommand::SetAutoSwitch { enabled } => {
                    info!(enabled, "automatic switch to NavBridge's picture at start");
                    auto_switch = enabled;
                    settings.update(|saved| saved.auto_switch = enabled);
                    next_snapshot = Instant::now();
                }
                // Kept, and told to a UI that connects later; the UI has
                // already asked for its frames in this shape.
                ClientCommand::SetAspectRatio { aspect_ratio } => {
                    info!(?aspect_ratio, "UI aspect ratio");
                    settings.update(|saved| saved.aspect_ratio = Some(aspect_ratio));
                    server.set_aspect_ratio(Some(aspect_ratio));
                }
                ClientCommand::StartPairing => {
                    bluetooth.start_pairing();
                    next_snapshot = Instant::now();
                }
                ClientCommand::StopPairing => {
                    bluetooth.stop_pairing();
                    next_snapshot = Instant::now();
                }
                ClientCommand::ConfirmPairing { accept } => {
                    bluetooth.confirm(accept);
                    next_snapshot = Instant::now();
                }
                ClientCommand::SetDefaultPhone { address } => {
                    info!(phone = ?address, "default phone for wireless Android Auto");
                    bluetooth.set_default_phone(address.clone());
                    settings.update(|saved| saved.default_phone = address);
                    next_snapshot = Instant::now();
                }
                // Only a wireless session ends; a phone on USB stays.
                ClientCommand::DisconnectPhone => {
                    if projection.snapshot().wireless {
                        bluetooth.disconnect();
                        projection.disconnect_wireless();
                    }
                    next_snapshot = Instant::now();
                }
                ClientCommand::ConnectPhone => {
                    bluetooth.connect();
                    next_snapshot = Instant::now();
                }
            }
        }

        for event in projection.take_events() {
            server.broadcast_event(ServerEvent::ProjectionEvent { event });
        }
        let heard = ibus.take();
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
            let phone = projection.snapshot();
            let wireless = wifi.snapshot();
            let session = phone.phone_connected || phone.streaming;
            bluetooth.update(wireless.enabled, wireless.hotspot, session);
            let vehicle = ibus.snapshot();
            projection.set_vehicle(&vehicle);
            // A change of gear makes a snapshot at once, so the camera starts
            // within a picture or two.
            if let Some(camera) = &camera {
                camera.set_reverse(vehicle.reverse == Some(true));
            }
            // The ignition off (for long enough): the Pi shuts down, which
            // stops this core first.
            if !powering_off && ibus.shutdown_due() {
                powering_off = true;
                info!("shutting the Pi down: the ignition is off");
                if let Err(e) = services::power::power_off() {
                    warn!(%e, "could not shut the Pi down");
                }
            }
            let mut status = system.snapshot();
            status.audio.call_volume_db = calls.as_ref().map(|calls| calls.volume());
            let snapshot = AppSnapshot {
                gnss: gnss.snapshot(),
                usb: projection.usb_snapshot(),
                projection: phone,
                system: status,
                wireless,
                bluetooth: bluetooth.snapshot(),
                vehicle,
                theme,
                auto_switch,
                clock_synced: navbridge_common::clock_synced(),
                reverse_view,
                car_model,
                camera: camera
                    .as_ref()
                    .map(|camera| camera.state().text())
                    .unwrap_or_default(),
            };
            server.broadcast_snapshot(snapshot);

            next_snapshot = Instant::now() + interval;
        }
        server.flush_pending();
        if let Some(db) = call_volume.settled(Instant::now()) {
            keep_call_volume(db);
        }
        let stopping = (&stop).read(&mut [0]).is_ok();
        // Rather than run on without video or phones: exit with an error, and
        // systemd starts the core again.
        let failure = projection.failure().filter(|_| !stopping);
        if stopping || failure.is_some() {
            if let Some(db) = call_volume.take() {
                keep_call_volume(db);
            }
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
        let wake = call_volume
            .due()
            .map_or(next_snapshot, |due| due.min(next_snapshot));
        server.wait(
            &[projection.event_fd(), ibus.event_fd(), stop.as_fd()],
            wake.saturating_duration_since(Instant::now()),
        );
    }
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
