# NavBridge architecture

## Design rules

1. `navbridge-core` owns USB, the Android Auto session, media and vehicle state.
2. `navbridge-ui` owns Slint presentation and keyboard and touch navigation
   only; touches on the projection go to the core, which passes them to the
   phone.
3. Control and state travel over a Unix domain socket as newline-delimited JSON.
4. Projection frames travel through tmpfs, never through the JSON socket.
5. The NavBridge UI is laid out at **400x240**, the panel's size, or at
   **320x240** for a 4:3 panel (Settings' Aspect ratio, or until it has chosen,
   frontend.toml's `width`); in a PC window, frontend.toml's `scale = 2` draws
   it twice as large. Android Auto runs at
   **800x480**, between margins of 80 columns on a 4:3 panel, so that the phone
   draws at 640x480; its DPI is configurable (default 160).
6. Video is H.264, or H.265 when chosen, decoded with FFmpeg: H.264 on the
   board's hardware decoder where there is one (Pi 4 / CM4), in software
   otherwise (Pi 5 / CM5); H.265 on the HEVC hardware of the Pi 4 and 5, in
   software without it.
7. Audio stays in the core.
8. Touch works alongside the keyboard: a touchscreen panel (libinput on the
   Pi), or the left mouse button in a PC window.
9. Restarting the UI does not end the phone's session.
10. The core does not run on with a broken part: when the Android Auto worker
    or the video decoder thread stops for good, the core exits with an error,
    and a panic in any thread aborts it (release builds). systemd then starts
    it again (`Restart=on-failure`): after 2 seconds, then waiting longer each
    time it fails again, up to 30 seconds, so a failure that does not clear
    does not restart it every 2 seconds.

## Processes

```text
navbridge-ui                          navbridge-core
------------                          --------------
Slint 400x240 (KMS)                   USB discovery and AOA switch
keys and touch          JSON IPC      Android Auto session (TLS, channels)
menu, Settings, System <--------->    H.264/H.265 decode, scale (FFmpeg)
projection view                       ALSA playback and microphone
       ^                              GPSD client, system metrics
       |                              Wi-Fi hotspot, BlueZ (wireless)
       |                              I-Bus (MCU USB serial)
       | /run/navbridge RGBA frames
       +----------------------------------------------
```

The socket defaults to `/run/navbridge/core.sock`, and the projection frames go
beside it, in `video.rgba`. systemd keeps that directory in tmpfs, open only to
the services' group (`RuntimeDirectoryMode=0770`), and keeps it while the core
restarts, so the UI's inotify watch on it holds. The run scripts use a private
temporary directory in tmpfs instead.

- UI to core: `hello`, `set_frame_size` (the size the UI shows projection
  frames at, in answer to the core's hello and at each change of shape),
  `request_snapshot`, `set_night_mode`, `set_parking_brake`,
  `hide_projection`, `resume_projection`, `navigation_input`, `touch`,
  `phone_action`, `set_wireless`, `set_dpi`, `set_video_codec`, `set_volume`,
  `set_microphone`, `set_call_volume`, `set_theme`, `set_aspect_ratio`,
  `start_pairing`, `stop_pairing`, `confirm_pairing`, `set_default_phone`,
  `disconnect_phone` and `connect_phone`. Settings' choices (wireless mode, DPI,
  the video codec, the audio codec's levels,
  the call volume, the UI's theme and aspect ratio, the default phone) are kept in
  `/var/lib/navbridge/settings.toml`, read once as the core starts and written
  again at each change; each service changes its own keys, without touching
  the others'. Hiding and resuming move the phone's video
  focus, so the phone stops sending video while the NavBridge menu is shown.
- Core to UI: `hello` (geometry check, the DPI requested from the phone, and the
  UI's shape as Settings chose it),
  `snapshot` (every 500 ms, on request, and when an I-Bus reading changes),
  `projection_event` (phone connected
  or disconnected, streaming started, phone asked for the NavBridge menu) and
  `input` (a car button, for the UI to act on as on its key).

The core's main loop sleeps in `poll()` on the listening socket, its clients and
two internal sockets that signal projection events and stop requests, so a
command is forwarded as soon as it arrives. The UI writes commands from its IPC
thread while a second thread blocks reading events and wakes the Slint loop for
each one.

## USB and the Android Auto session

- Discovery: devices with an MTP/PTP or ADB interface, or already in accessory
  mode, are switched to Android Open Accessory (AOA) mode. A device that cannot
  be opened or does not speak AOA is skipped until it is replugged, so it cannot
  hide a phone on another port.
- At startup, a phone still in accessory mode from an earlier run is reset so its
  first session starts fresh.
- A reader thread queues 16 KB bulk transfers. The session thread sleeps until USB
  data, a command or microphone audio arrives, and at least every 100 ms for pings.
- The session runs unchanged over TCP, with its own reader thread waking the
  session the same way: for phones on the hotspot (wireless mode), and for the
  phone's head unit server (Android Auto developer settings, through
  `adb forward`) when `head_unit_server` is set. USB comes first, then the
  hotspot, then the head unit server; one phone at a time.
- The session exchanges versions, runs TLS 1.2 (the phone's certificate chain is
  checked against the Google Automotive Link CA), answers service discovery and
  opens the input, sensor (night mode, parking brake and driving status;
  location while a GNSS receiver is connected; and speed with a receiver or the
  I-Bus: the fixes' while one under 2 seconds old gives it, else the I-Bus's),
  video, three audio and microphone channels. The driving status has no restrictions while the parking
  brake is on and the car stands still, and all of them otherwise, the brake
  counting as off until first reported. While the I-Bus is read, the parking
  brake is the cluster's handbrake and any speed above 0 km/h restricts; the
  UI's parking brake is ignored. The GNSS service passes
  each GPSD fix straight to the session thread.
- The service discovery's video channel names H.265 (codec 7, in its video
  configuration's field 10) when Settings chose it, and no codec for H.264. The
  phone's setup request names the codec it chose, H.264 by a phone without
  H.265, and the decoder follows it.
- While bluez-alsa runs as a hands-free device (`org.bluealsa` on the system
  bus), the service discovery also offers the car's Bluetooth (channel 8: the
  adapter's address, pairing by comparing a code), so the phone takes its calls
  there. The phone asks whether the car has paired with it, and the core answers
  from BlueZ; paired, the core then opens the phone's hands-free connection
  (BlueZ's `ConnectProfile`, on a thread), as a phone does not always open it
  itself on a new pairing. The calls service asks bluez-alsa four times a second (every two
  seconds while it is not running) whether a hands-free source runs; while one
  does, a call is on, and two threads copy 20 ms blocks at its rate: the
  caller to the playback device, and the capture device to the caller. Each
  way buffers 240 ms and plays once 80 ms is queued, as Bluetooth delivers call
  audio unevenly. The caller plays at the call volume, in dB over the codec's
  volume, which a call takes at once: a block that would clip is turned down
  just enough, then comes back up by 0.25 dB a block. They stop when the call's
  audio does, and log how often each way ran dry (`late`) or overflowed.
- On SIGTERM or SIGINT the core asks the phone to end the session and waits up to
  one second for its reply before exiting.

## Video

```text
Phone: one H.264 or H.265 access unit per Android Auto message (the codec
configuration first: SPS/PPS, and VPS for H.265)
    |
    v
FFmpeg decoder for the codec the phone chose, one packet per message (no
parser delay): h264_v4l2m2m where the board has it, hevc with the DRM hwaccel
(rpi-hevc-dec, frames copied out of their DRM buffers), else the software h264
or hevc; a failing hardware decoder gives way to software, which starts from
the last configuration and a new keyframe
    |
    v
libswscale (area, 2:1 averaging, full chroma): 800x480 -> 400x240 RGBA, for the newest
decoded picture only when several queued up; a 4:3 UI gets the middle 320
columns of it, between the phone's margins
    |
    v
/run/navbridge/video.rgba: header + pixels, replaced atomically
    |
    v
Slint image, loaded as soon as inotify reports the new file
```

The 400x240 UI and Android Auto's 800x480 share the same aspect ratio, so the
whole picture is scaled with no crop or letterbox. For a 4:3 UI, the scaled
picture is cropped to the 640x480 the phone draws in, between its margins. The
decoder queue is shallow: if it overflows, frames are dropped until
the next keyframe (H.264 IDR, H.265 IDR or CRA), which the core requests by
taking the phone's video focus
away and giving it back.
Persistent `memfd`/`mmap` buffers would avoid the per-frame file replacement.

## Audio

Media (48 kHz stereo), speech such as guidance and the assistant (16 kHz mono)
and system sounds (16 kHz mono) go to ALSA through `plug` and `dmix`, so the
streams mix. Media is ducked while the phone holds transient audio focus. The
microphone is captured at 16 kHz mono and sent to the phone while it keeps the
microphone open, as many 20 ms blocks at a time as the window it asks for
(1-10) allows; the others wait for its acknowledgements, up to 200 ms, and only
older ones are dropped. The core logs the window when the phone opens the
microphone, and how many blocks it dropped when it closes it. Neither audio
thread polls: playback sleeps in `poll()` until
new samples arrive or ALSA has room for queued ones, and capture sleeps until
the phone opens the microphone, then blocks on each 20 ms read.

## Wireless mode

The Wi-Fi service switches `wlan0` (core.toml's `[wireless] interface`, with
the hotspot's channel) with `nmcli` on its own thread, so the main loop never
waits for NetworkManager. On, it activates the `navbridge-hotspot`
profile: a 5 GHz access point in NetworkManager's shared mode, whose DHCP server
gives phones an address. The profile is created on first use and never
autoconnects. Off, and when the core stops, it deactivates the profile, and
NetworkManager's autoconnect returns to the saved home network; a crash or a
reboot also ends there. The choice is kept in `/var/lib/navbridge`; the core's
`--wireless` flag starts with it on without changing what is kept. A hotspot
that fails or drops is started again, waiting longer each time. Once the
hotspot has started, the service keeps its password, which the snapshot
carries only while Settings' Password shows it (`ClientCommand::ShowWifiPassword`).

The Bluetooth service, also on its own thread, talks to BlueZ over D-Bus (zbus)
while wireless mode is on. It registers:

- a pairing agent (DisplayYesNo): BlueZ hands it the phone's 6-digit code, the
  UI shows it and the user's answer goes back. Pairing is refused unless the
  user opened it, and is closed again after 2 minutes or the first pairing;
- the Android Auto wireless service, on an RFCOMM channel the kernel finds free
  (BlueZ's own SIM access service holds 8, the channel wireless dongles use);
  phones look the channel up. Registration checks that BlueZ really listens
  there. BlueZ hands each connection over non-blocking; the handshake makes it
  wait, up to 20 seconds for each of the phone's answers. A phone that connects
  while the hotspot is still starting first waits, up to 15 seconds, for it.
  The handshake sends the phone the hotspot's address, port 5288, network name,
  password and BSSID; the phone joins the hotspot, reports whether it could,
  and opens the session on 10.42.0.1:5288, where the core listens from the
  start (IP_FREEBIND) and accepts it at once;
- a headset service: as soon as wireless mode is on, so that Bluetooth and the
  hotspot start together, again once the hotspot is up if no phone answered,
  and then every 20 seconds while no phone has a session or is setting one up,
  NavBridge connects to the paired phones as a headset, which makes the phone's
  Android Auto look for the wireless service. The headset connection is closed
  at once. Phones are called one after another until one's Android Auto
  connects; a phone that answered gets 3 seconds for that before the next is
  called, so that two phones do not set up at once. With a default phone
  chosen in Settings, only that one is called, while it is paired. After
  Settings' Disconnect, which asks the phone on the hotspot to end its session,
  no phone is called and the wireless service closes that phone's connection,
  until Connect or wireless mode is next turned on.

Both services require a paired phone over an encrypted link.

## I-Bus

The I-Bus service reads the carrier board's microcontroller on its own thread: one
line per frame the board hears, which the service checks (length, XOR
checksum) and decodes when the instrument cluster sends it: ignition (`11`),
road and engine speed (`18`), outside and coolant temperature (`19`), the
on-board computer's range and consumption (`24`, as text), and the handbrake
and reverse gear, manual or automatic
(`13`, sensor status), and when the light module sends it: the low beam
(`5B`, lamp status). The main loop hands each snapshot to the Android Auto service, which
takes the speed, the handbrake and the low beam from it; the low beam's changes
set night mode. While the snapshot says reverse, the UI covers every screen
with its reverse page, the camera's or the PDC's as Settings' Reverse chooses;
with None, the screen stays as it is. It
opens the port raw and exclusive, so GPSD cannot
probe it, and never at 1200 baud, which would restart the board into its
bootloader. It waits for bytes in `poll()`, at most 500 ms so that it can stop,
and reopens the port every 2 seconds while it is missing. Each reading keeps
when it was heard: speeds expire after 10 seconds, and every reading once the
bus has been quiet for 10 seconds or the board is gone. The `vehicle` part of
the snapshot carries the readings, the link's status and its frame counts. A
changed reading wakes the main loop, which sends a snapshot at once rather than
at the next 500 ms one.

The service also decodes the board monitor's buttons (`48`: presets, arrows,
MENU, CLOCK, tape direction and the knob's press, and knob turns `49`, from
`F0`) and the steering wheel's (`3B` from `50`),
pressed, held or released, and maps them through `[ibus.buttons]` to the UI's
actions. Each press becomes a tap for the UI (holds and releases are not used
yet), sent through an event channel that wakes the main loop, which passes it on as
`ServerEvent::Input`; the UI handles it as a key, alongside the keyboard's.
The core only reads the I-Bus; what goes on it, the board's firmware builds
from three commands. With Settings' Automatic switch on
(`auto_switch` in settings.toml, passed in `IbusConfig`), `RGB RPI` the first
time the port opens after the core starts; the switch applies at the next
start, and a port that opens again later gets nothing. And at Settings' Set
car clock (`ClientCommand::SetCarClock`), `TIME YYYY-MM-DD HH:MM:SS`, the Pi's
local time when the line goes: the main loop checks that the clock is
synchronized (`navbridge_common::clock_synced`: `adjtimex`, as `timedatectl`
does, which the UI also asks before its menu shows the time) and asks the
service, which
raises a flag that the reading thread sends on, between reads, while the port
is open. And `PDC ON` or `PDC OFF`, whether Settings' Reverse is PDC
(`IbusService::set_pdc`): the reading thread sends it at each change, and
`PDC ON` again at each opening of the port, as the firmware starts without.
With it on, the firmware asks the PDC (`3F 03 60 1B`) while the car is in
reverse, and the PDC (`60`) answers with `A0` and its eight distances, which
the state keeps for 2 seconds (`VehicleSnapshot.pdc`). The board's `TIME`,
`PDC` and `ERROR` replies are logged. The board says
which picture the screen shows, `RGB RPI` (NavBridge's) or `RGB NAV` (the
factory navigation's), on opening and at each change; the
state keeps the last one until the interface goes away, and buttons count only
under `RGB RPI`. Readings count whatever the picture, among them the cluster's
ignition off: from that, the state keeps when the ignition went off, through
the bus falling quiet, and the main loop shuts the Pi down through logind's
`PowerOff` at its next snapshot, or once the ignition has stayed off for
`shutdown_delay_s`.

## Keyboard

`keyboard.toml` maps Slint key events to UI actions. In Android Auto, Up/Down
are D-pad keys and Left/Right are rotary steps; media, call, assistant and home
keys are sent as Android key codes, and the navigation and media app keys as
Android Auto's own car buttons. Select and Back send press and release together
when pressed, because Android acts on the release; they have no long press.

## Slint backends

- Raspberry Pi: LinuxKMS without a seat, software renderer
  (`navbridge-ui/direct-kms`).
- Desktop development: a winit window (`navbridge-ui/desktop`).

Both use the same `app.slint`.

## Reverse

Settings' Reverse (`reverse_view` in settings.toml, `ClientCommand::SetReverseView`,
`AppSnapshot.reverse_view`) chooses the reverse page: none, the camera or the
PDC. The UI covers every screen with it while the snapshot says reverse and
the view is not None.

`services/camera` captures a V4L2 device: a USB 2.0 grabber for an analog
camera (UVC, or the kernel's `usbtv` or `stk1160`), giving YUYV or UYVY, or an
analog camera through an ADV7280-M decoder on the CSI-2 port (the kernel's
`adv7180` driver), giving UYVY fields. The main loop starts the service while
the view is Camera, and drops it otherwise, with `[camera] device` from
core.toml or, without one, the first `/dev/v4l/by-id/usb-*-video-index0`, and
the projection's `FrameSize`, so that its frames follow the UI's size. The
device is opened and its format agreed as soon as it is there, and looked for
again every 2 seconds while it is missing; it streams memory-mapped buffers
only while the I-Bus reports reverse, which the main loop passes on at each
snapshot (a change of gear makes one at once). Each picture is scaled through
the projection's scaler (`services/frames.rs`) to the UI's frame size and
replaces `camera.rgba`, beside `video.rgba` and in its format; the file is
removed when reverse ends. Of an interlaced picture only the top field is
shown: it holds the 240 lines the UI has, so no deinterlacer is needed and
nothing combs. The UI watches `camera.rgba` as it does the projection's
frame, and until a picture comes writes out the camera's state,
`AppSnapshot.camera`: `No camera connected` while there is none it can use,
nothing while one starts. The capture path has not yet run on a camera; the V4L2 structures are
checked against the kernel's ioctl numbers.

The PDC's page draws from `VehicleSnapshot.pdc` (see the I-Bus above), in
the UI's `pdc.rs`: around each bumper four fields, ring sectors turning about
a point inside the car so that the corner ones reach round its corners, and in
each a band at its sensor's distance (150 cm at the field's edge), coloured by
how close it is; none while the PDC does not answer. They go to Slint as SVG
path commands in the page's pixels (`Path`, which the software renderer draws
with the `software-renderer-path` feature). Over them, the car: an SVG seen
from above, front to the left, coloured with the theme's text colour
(`colorize`). Settings' Car (`car_model` in settings.toml, `CarModel`,
`AppSnapshot.car_model`) picks it: each listed model's `cars/<model>.svg`,
built in, or for Default `cars/default.svg` (the E46's) or frontend.toml's
`pdc_car`, loaded at start. The drawings are 512 by 248, front to the left,
which `pdc.rs` takes as the car's proportions (`CAR_ASPECT`), so that each
fills the car's place and the fields meet its bumpers; drawn front up, they
are turned inside the SVG.

## CarPlay (prepared, not started yet)

Native CarPlay, with Apple's MFi authentication coprocessor on the board's I²C:
the module's SDA0/SCL0 (pins 82 and 80), which a CM4 (`dtparam=i2c_vc=on`,
GPIO44/45 behind the i2c0 mux) and a CM5 (`dtparam=i2c_csi_dsi0=on`, RP1's
i2c6 on GPIO38/39) both show as `/dev/i2c-10`, at 0x10. core.toml's
`[carplay]` names the bus and the address (`mfi_bus`, `mfi_address`); without
an address the core tries 0x10, then 0x11. `services/carplay` has its bottom
layers: the coprocessor
(certificate and challenge signatures), iAP2's link packets and control
session messages, the authentication exchange, and putting a wired iPhone in
its CarPlay USB configuration through sysfs, which adds an NCM network link;
the Pi stays the USB host. Next: iAP2's reliable delivery and identification,
the wired (usbmux, the iPhone's CarPlay service) and wireless (iAP2 over
Bluetooth RFCOMM, then the hotspot) transports, and the CarPlay session over
IP, whose H.264 screen goes into the projection's video pipeline. Android
Auto's USB discovery must then leave Apple's devices alone.

## Next

- IBUS: battery voltage and oil temperature.
- iPhone CarPlay: see above.
