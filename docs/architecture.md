# NavBridge architecture

## Design rules

1. `navbridge-core` owns USB, the Android Auto session, media and vehicle state.
2. `navbridge-ui` owns Slint presentation and keyboard and touch navigation
   only; touches on the projection go to the core, which passes them to the
   phone.
3. Control and state travel over a Unix domain socket as newline-delimited JSON.
4. Projection frames travel through tmpfs, never through the JSON socket.
5. The NavBridge UI is laid out at **400x240**, the panel's size, or at
   **320x240** for a 4:3 panel (settings.toml's `aspect_ratio`, which the core
   tells the UI as it connects); in a PC window, frontend.toml's `scale = 2` draws
   it twice as large. Android Auto runs at
   **800x480**, between margins of 80 columns on a 4:3 panel, so that the phone
   draws at 640x480. Android Auto negotiates the UI size (as a DPI, default 160), margins and
   video codec during setup. Changing any of these preferences restarts the
   active USB or wireless session. CarPlay uses the same margins and 800x480,
   and takes no DPI: it draws its interface smaller on a larger screen, so the
   UI size sets the millimetres the display is said to measure, 172 by 103 for
   Small and 151 by 91 for Normal. Changing the UI size, aspect ratio or codec
   restarts CarPlay through the existing receiver.
6. Video is H.264, or H.265 when chosen, decoded with FFmpeg: H.264 on the
   board's hardware decoder where there is one (Pi 4 / CM4), in software
   otherwise (Pi 5 / CM5); H.265 on the HEVC hardware of the Pi 4 and 5, in
   software without it. Auto, the default, asks for the codec the board
   decodes in hardware, H.264 first, else H.264. The session tracks the
   selected preference separately from the offered and negotiated codecs
   so automatic selection and fallback cannot trigger a restart loop.
7. Audio stays in the core.
8. Touch works alongside the keyboard: a touchscreen panel (libinput on the
   Pi), or the left mouse button in a PC window.
9. Restarting the UI or the helper does not end the phone's session.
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
camera and PDC         <--------->    H.264/H.265 decode, scale (FFmpeg)
projection view                       ALSA playback and microphone
       ^                              GPSD client, system metrics
       |                              Wi-Fi hotspot, BlueZ (wireless)
       |                              I-Bus (MCU USB serial)
       | /run/navbridge RGBA frames
       +----------------------------------------------
```

`navbridge-helper`, a third process, uses the same socket: it serves the
settings and update page to a phone (see [Settings page](#settings-page)).

The socket defaults to `/run/navbridge/core.sock`, and the projection frames go
beside it, in `video.rgba`. systemd keeps that directory in tmpfs, open only to
the services' group (`RuntimeDirectoryMode=0770`), and keeps it while the core
restarts, so the UI's inotify watch on it holds. The run scripts use a private
temporary directory in tmpfs instead.

- The display requests a snapshot and frame size and forwards touch, navigation,
  phone actions, day/night and parking-brake input. It restores projection focus
  when the phone requests the host UI, for which the core has the board show
  the navigation's picture (`RGB NAV`); CarPlay's requestUI is the same event.
  In a car with a real CD changer (`CHANGER` `real`), the display draws the CD
  changer menu's NavBridge page itself instead: once the splash's Connections
  button opens it while no phone streams, and at the phone's host UI request,
  for which the core does not switch the picture. Its AA - CarPlay, or Back,
  closes it. Its choices go to the core as `choose` commands,
  applied as the CD changer menu's, and `list_phones` as its phones' page opens.
- The core sends geometry in its hello (and again at once when the menu
  chooses another shape), projection lifecycle and I-Bus input
  events, and snapshots at startup, on request, on vehicle changes and periodically.
  Reverse gear and the configured reverse view determine display priority. The
  shared projection frame file supplies the picture once a session is streaming.
- The core loads operational preferences from settings.toml at startup. The IPC
  carries no settings: only the CD changer menu (see the I-Bus below), or the
  display's in its place, changes them while the core runs, and writes the
  file again. The boot splash and the display read its theme themselves, for
  the splash's picture before the core runs. The snapshot carries only what the
  UI draws: the projection's state, the car's readings, the reverse view, the
  camera's state, the PDC's car and colours, and for the display's menu the
  paired phones, pairing, wireless mode and the hotspot's password.

The core's main loop sleeps in `poll()` on the listening socket, its clients and
two internal sockets that signal projection events and stop requests, so a
command is forwarded as soon as it arrives. The UI writes commands from its IPC
thread while a second thread blocks reading events and wakes the Slint loop for
each one.

## USB and the Android Auto session

- Discovery: devices with an MTP/PTP or ADB interface, or already in accessory
  mode, are switched to Android Open Accessory (AOA) mode. A device that cannot
  be opened or does not speak AOA is skipped until it is replugged, so it cannot
  hide a phone on another port. Apple's devices (vendor 0x05AC) are left to
  CarPlay: their PTP interface looks like a phone's, but they are never opened.
- At startup, a phone still in accessory mode from an earlier run is reset so its
  first session starts fresh.
- A reader thread queues 16 KB bulk transfers. The session thread sleeps until USB
  data, a command or microphone audio arrives, and at least every 100 ms for pings.
- The session runs unchanged over TCP, with its own reader thread waking the
  session the same way: for phones on the hotspot (wireless mode), and for the
  phone's head unit server (Android Auto developer settings, through
  `adb forward`) when `head_unit_server` is set. USB comes first, then the
  hotspot, then the head unit server; one phone at a time.
- One phone has the projection and its sound, Android or iPhone: the last
  that connected (`android_auto::turns`, kept in the projection's state). A
  CarPlay session that starts at the receiver while Android Auto runs asks it
  to end (ByeBye) and waits up to 3 s for it, and that Android phone (its
  hotspot address, or USB) is turned away while CarPlay runs. An Android
  phone that connects while CarPlay runs ends the receiver's connections and
  waits for CarPlay's view to come back; the iPhones whose iAP2 link was open
  then are held: their CarPlayAvailability waits, logged as `took the
  projection`, until Android Auto ends. A link that opens later is not held,
  so that iPhone takes the projection back. A phone that waits goes on
  waiting 10 s after the other's session ends, for one that starts again, as
  a new UI shape asks.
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
  each GPSD fix straight to the session thread. With CarPlay on, it also asks
  GPSD for NMEA, which GPSD makes from the receiver's own protocol, with its
  time, and keeps the GGA and RMC sentences for the iPhones' iAP2 links
  (`carplay::location`). GPSD's NMEA lines do not name their device: the board
  has one receiver at a time, so they are the selected receiver's. The core's
  I-Bus snapshots go there too: while no fix under 2 seconds old carries a
  speed, as for Android Auto, each snapshot's speed becomes Apple's PASCD
  sentence.
- The service discovery's video channel names H.265 (codec 7, in its video
  configuration's field 10) when configured, and no codec for H.264. The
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
  just enough, then comes back up by 0.25 dB a block. CarPlay's calls play at
  the same volume (`calls::CallVolume`, shared). They stop when the call's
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

The codec's input runs from the core's start to its end, read and dropped by
its own thread, and the microphone's users (Android Auto, CarPlay, calls) join
it through `dsnoop`. Behind the board's USB hub, on the CM5's `dwc2`
controller, the codec does not start its input once its output plays, and the
output crackles while it tries: a call during Android Auto's music did that
for the whole call. The core logs `the codec's input runs` at its start.

## Wireless mode

The Wi-Fi service switches `wlan0` (core.toml's `[wireless] interface`, with
the hotspot's channel) with `nmcli` on its own thread, so the main loop never
waits for NetworkManager. On, it activates the `navbridge-hotspot`
profile: a 5 GHz access point in NetworkManager's shared mode, whose DHCP server
gives phones an address. The profile is created on first use and never
autoconnects. Off, and when the core stops, it deactivates the profile, and
NetworkManager's autoconnect returns to the saved home network; a crash or a
reboot also ends there. Wireless mode is `wireless_android_auto` in
settings.toml, as the core starts; the core's `--wireless` flag starts with it
on without changing the file, and the CD changer menu's `WIRELESS` switches it
and saves it. A hotspot that fails or drops is started again, waiting longer
each time. The service logs what the Wi-Fi does at debug level. The hotspot's
password stays in NetworkManager's profile: 14 letters and digits, which the
menu's `PASSWORD` shows. The service reads it as the core starts, and replaces
one the car's screen cannot show, longer as an earlier NavBridge made it.

The Bluetooth service, also on its own thread, talks to BlueZ over D-Bus (zbus)
while wireless mode is on, while pairing is open, and to list the paired phones
for the menu's `PHONES`, whenever the board asks. It registers:

- the default pairing agent. While the menu's `PAIRING` is open (2 minutes,
  wireless mode on or off), the adapter is discoverable and pairable, and the
  agent accepts any phone, whichever method it pairs with (a code unseen, as
  the car's screen cannot compare it, none, or PIN 0000), trusts it, and
  accepts its services. The service watches BlueZ's devices meanwhile, and
  closes pairing once a device not paired before has paired. Otherwise the
  agent refuses a phone that asks to pair, and the services of a phone that is
  not trusted. `bluetoothctl` on the Pi also pairs
  and trusts phones, its own agent answering for the pairings it asks;
- the Android Auto wireless service, on an RFCOMM channel the kernel finds free
  (BlueZ's own SIM access service holds 8, the channel wireless dongles use);
  phones look the channel up. Registration checks that BlueZ really listens
  there. BlueZ hands each connection over non-blocking; the handshake makes it
  wait, up to 20 seconds for each of the phone's answers. A phone that connects
  while the hotspot is still starting first waits, up to 15 seconds, for it.
  The handshake sends the phone the hotspot's address, port 5288, network name,
  password and BSSID; the phone joins the hotspot, reports whether it could,
  and opens the session on 10.42.0.1:5288. Enabling wireless mode opens the
  listener even before the hotspot has its address (IP_FREEBIND). Disabling
  it closes the listener, cancels pending Android Auto Bluetooth handshakes
  and asks a phone projecting over Wi-Fi to end its session.
  USB, the developer head unit server and Bluetooth hands-free
  calls remain independent of that listener;
- a headset service, only while bluez-alsa does not run. As soon as wireless
  mode is on, so that Bluetooth and the hotspot start together, again once the
  hotspot is up if no phone answered, and then every 20 seconds while no phone
  has a session or is setting one up, NavBridge calls the paired phones, which
  makes the phone's Android Auto look for the wireless service. While
  bluez-alsa runs, a phone is called on its hands-free service (BlueZ's
  `ConnectProfile` on `0x111f`), a connection that stays open for its calls,
  and no headset is offered, so that the phone knows the car only as a
  hands-free device; each round checks for bluez-alsa, which may start after
  the core. Without it, a phone is called as a headset, a connection closed at
  once. A phone already connected counts as answered and is not called again:
  its hands-free connection stays open, so a phone whose Android Auto ends
  while it is open is not woken again until it reconnects. Phones are called
  one after another until one's Android Auto connects; a phone that answered
  gets 3 seconds for that before the next is called, so that two phones do not
  set up at once. With a default phone configured in settings.toml, only that
  one is called, while it is paired.

Both services require a paired phone over an encrypted link. The menu's
`Disconnect` on a phone calls BlueZ's `Device1.Disconnect`; until wireless mode
is next turned on, that phone is not called and its Android Auto is turned away
from the wireless service. If it set up the wireless session, the projection
ends that session too. An iPhone's CarPlay runs over Wi-Fi, which its
Bluetooth's end leaves up. NavBridge closes that phone's iAP2 links and
receiver connections and invalidates pending session starts. Disconnect
preserves the pairing and turns away new links until wireless mode restarts.

After BlueZ unpairs a phone, `Forget` also removes all its linked CarPlay
keys, even with wireless mode or CarPlay disabled. Android Auto checks
pairing directly with BlueZ. It keeps no separate per-phone key.

The receiver associates each connection with the BlueZ device sent to it
by CarPlayStartSession. Pair-setup saves the iPhone's identifier and public
key in `carplay-key.json` alongside a `devices` map from identifier to BlueZ
device path. Older files lack this map. A successful pair-verify links the
existing key on the next connection. Forget leaves unidentified keys alone
to avoid removing a different phone's pairing.

## I-Bus

The I-Bus service talks with the carrier board's microcontroller on its own
thread, in the board's USB protocol 1 (NavBridge_CM4's `firmware/protocol.md`):
the board decodes the I-Bus and sends named events, and every command the core
sends gets one reply, `OK` or `ERR`, in order. `services/ibus/protocol.rs`
reads the lines (`OK <command> k=v...`, `ERR <command> <code> ...`,
`EVT <topic> k=v...`, the menu's `value=` running to the end of the line) and
skips what it does not know: topics, fields, capabilities, and choices or `-`,
which read as unknown. `mod.rs` keeps the commands sent in a queue, each until
its reply, and the session.

At each opening of the port the service sends `HELLO 1`. The board's `OK HELLO
proto=1 fw= board= caps=` starts the session; the state topics follow, each
whole: ignition (`EVT IGN`), road and engine speed (`SPEED`), outside and
coolant temperature (`TEMP`), the on-board computer's range and consumption
(`OBC`), the handbrake and reverse gear (`SENSORS`), the low beam (`LIGHTS`),
the PDC (`PDC`), the picture (`RGB`) and the CD changer emulator (`CHANGER`:
`real` when the car has its own CD changer, which keeps the emulator off).
Each holds in the state until the
board sends its topic again; nothing expires, as the board sends only changes.
A protocol 0 firmware answers `ERROR unknown command`: the status says `MCU
firmware too old`, and the service sends it nothing more. The service then
sends the session settings, which the board forgets when the port closes:
`PDC ON` if the configured reverse view is PDC and the firmware has `pdc`
(`IbusService::set_pdc`, which also sends `PDC ON` or `PDC OFF` at each
change), and `MENU ON` if it has `menu`. With automatic display selection
enabled (`auto_switch` in settings.toml, passed in `IbusConfig`), it also
sends `RGB RPI` after the first `HELLO` since the core started; the switch
applies at the next start, and a later session gets nothing.

The main loop's requests (the PDC, the clock, the menu's values) reach the
thread through an event channel whose descriptor the thread polls with the
port's, so they go at once. The thread opens the port raw and exclusive, so
GPSD cannot probe it, and never at 1200 baud, which would restart the board
into its bootloader; it waits at most 500 ms so that it can stop, and reopens
the port every 2 seconds while it is missing. The `vehicle` part of the
snapshot carries the readings, the picture, the link's status and its event
counts; speeds are cleared while the ignition is off, and everything while
there is no session. A changed reading wakes the main loop, which sends a
snapshot at once rather than at the next 500 ms one. The main loop hands each
snapshot to the Android Auto service, which takes the speed, the handbrake and
the low beam from it; the low beam's changes set night mode. While the
snapshot says reverse, the UI covers every screen with its reverse page, the
camera's or the PDC's as configured in settings.toml; with None, the screen
stays as it is. With `PDC ON`, the firmware asks the PDC while the car is in
reverse, and sends its eight distances (`EVT PDC state=asking`) into
`VehicleSnapshot.pdc`; out of reverse it sends `-`, which clears them.

The board sends the car's buttons, `EVT BTN name= phase= steps=`, only while
the display shows the Pi's picture, by the names of `[ibus.buttons]`, which
maps them to the UI's actions. Each press becomes a tap for the UI, one per
knob detent (holds and releases are not used yet), sent through an event
channel that wakes the main loop, which passes it on as `ServerEvent::Input`;
the UI handles it as a key, alongside the keyboard's.

With `set_car_clock` in core.toml's `[ibus]` (on by default), the main loop
sets the car's clock once a start: at each snapshot until then, it checks that
the Pi's clock is synchronized (`navbridge_common::clock_synced`: `adjtimex`,
as `timedatectl` does) and asks the service, which sends `TIME YYYY-MM-DD
HH:MM:SS`, the Pi's local time when the line goes, once the board is
connected and its firmware has `clock`. Its `OK TIME at= wait=` and the later
`EVT CLOCK result=sent|busy` are logged.

The CD changer menu's events (`EVT MENU_OPEN`, `MENU_GET section=`, `MENU_SET
key= value=`) go to the main loop as `MenuRequest`s; `menu.rs` answers a
section with one `MENU VALUE <KEY> <value>` per key, from the settings and the
services' snapshots, and applies a choice (`Core::apply`), saving a setting to
settings.toml, then sends the value as it now is. `PHONES` and `WIRELESS` go
to the Bluetooth and Wi-Fi services: pairing, the paired phones and their
disconnection, wireless mode and the hotspot's password.

The board reports phone actions by row key alone. The core fills the four
rows from one Bluetooth snapshot and keeps each row tied to its BlueZ device
path across polls. Removing a phone leaves its row inactive. Opening another
section or receiving `MENU_OPEN` clears the assignments.

The UI receives each paired phone's name and ID together. It tracks the
highlight and phone page by ID and sends that ID with Disconnect or Forget.
The core resolves both menus' selections against the current paired devices
before queuing a Bluetooth request. Update the UI and core together because
the IPC format changed. Commands containing numeric positions are rejected.

Readings count whatever the picture, among them the ignition off: from that,
the state keeps when the ignition went off, through the interface going away,
and the main loop shuts the Pi down through logind's `PowerOff` at its next
snapshot, or once the ignition has stayed off for `shutdown_delay_s`.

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

`reverse_view` in settings.toml (`AppSnapshot.reverse_view`), or the CD
changer menu's `REVERSE`, chooses the reverse page: none, the camera or the
PDC. The UI covers the projection with it while the snapshot says reverse and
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
(`colorize`). `car_model` in settings.toml ( `CarModel`,
`AppSnapshot.car_model`) picks it: each listed model's `cars/<model>.svg`,
built in, Sedan's by default, unless frontend.toml's `pdc_car`, loaded at
start, replaces it. The drawings are 512 by 248, front to the left,
which `pdc.rs` takes as the car's proportions (`CAR_ASPECT`), so that each
fills the car's place and the fields meet its bumpers; drawn front up, they
are turned inside the SVG.

## Settings page

`navbridge-helper` serves a page of settings and updates to a phone's browser
over Bluetooth. The phone shares its connection (Android's Bluetooth tethering) and
the Pi joins it: the phone then reaches the Pi like any device behind it, while
the Wi-Fi stays as it is. The hotspot could not do this: Android gives a
network that an app such as Android Auto asked for to that app alone, so a
browser on the same phone never reaches it.

- **Joining.** BlueZ says which paired phones are connected and offer a network
  access point (service 0x1116); `nmcli device connect` joins one, with
  NetworkManager's own connection for it. The phone does not say whether
  tethering is on: with it off, it drops the connection at once. So the helper
  tries every 5 seconds for 2 minutes after a phone connects, then every 20,
  but not while the car moves or a phone's session starts. Once joined, it sets
  `never-default` on that connection, not in the saved profile, to keep the
  Pi's own traffic off the phone's mobile data, except for an update.
- **Reach.** The server listens at the Pi's address on `bnep*` alone, and
  answers only addresses of that network. It closes with the connection.
- **Access.** There is no code or login: the phone was trusted when it was
  paired. What is kept out is another website open on that phone, whose page
  could have the browser send commands. Every request but the page itself must
  be `application/json`, or `application/octet-stream` for an archive, which a
  browser sends for another site only with this server's permission, never
  given. The `Host` must be an IP address, so that a
  name made to lead here does not work either. The hotspot's password never
  reaches the page.
- **Settings.** The helper changes nothing itself. It sends `list_settings` and
  `set {key, value}`, with the CD changer menu's keys and values, and the core
  answers with every setting, its value and the values it takes. Phones go
  through `choose`, as from the UI's own menu.
- **The QR code on the screen.** The helper sends `show_web_page` with the
  address, and whether the page has been opened, every 3 seconds or so. The core
  passes them to the UI in its snapshots, for 10 seconds after the last. The QR
  code stays until the page is open or any button or touch sends it away. Over a
  phone's picture or the menu, it also goes as the car moves. The reverse view
  always comes first.
- **Maintenance mode.** The page's switch, off at each start of the helper. The
  helper starts no update without it. While it is on, or an update runs, the
  helper sends `hold_phones` every 3 seconds or so, with a text for the car's
  screen. The core ends the session, over USB too, and starts no other; Bluetooth
  and the hotspot stay up. It lets phones back in 10 seconds after the last
  `hold_phones`, so a helper that dies holds nothing. The mode ends with the
  phone's connection, or 10 minutes after the page's last request.
- **The phone's internet.** The Pi may use it while maintenance mode is on or an
  update runs, and while the Update section is open, to look for a release: until
  10 seconds after the page's last `/api/updates`, which it asks for every second.
- **NavBridge's update.** The helper has no rights to install anything. A polkit
  rule lets it start `navbridge-update.service`, which takes no parameter and runs
  `navbridge-helper --install-update` as root. That finds the newest release on
  GitHub with a package for this system, and goes on only if GitHub's comparison
  of the two commits says that it is newer. It downloads the package with curl,
  going on after a lost connection, and checks its SHA-256 against the one GitHub
  lists. Once the car stands still, it keeps the installed files in a tar archive
  and runs the release's installer. If that fails, or the services do not run
  steadily, it puts the files back. Its progress is in
  `/run/navbridge-update/status.json`, since the helper restarts too.
- **An archive from the phone.** The page sends it as the body of `POST
  /api/file`, up to 100 MB, which the helper writes to its cache folder,
  `/var/cache/navbridge-helper`, as it comes. A later one takes the place of one
  under way. The server takes it through a small receive buffer, so that the
  phone does not queue seconds of it for Bluetooth and the page's other requests
  still get through. Once whole, `tar` reads it to its end, and its
  `release.info` must name this system. **Install** renames it to
  `install.tar.gz` and starts the same `navbridge-update.service`, which first
  looks for that file, moves it to its own folder, checks it again and installs
  it as above, whatever its version. Without that file it asks GitHub. Nothing signs these archives: a paired phone
  that shares its connection, and anything that runs as the helper's account,
  can have root install one. A release from GitHub is still checked against the
  SHA-256 listed there.
- **The board's update.** The core sends `DFU` to the board on
  `start_bootloader`, and `dfu-util` writes `/opt/navbridge/firmware`'s image to
  the bootloader (USB 0483:5741, open to `plugdev`). The bootloader starts only a
  whole firmware and waits otherwise. The update has worked once the core reads
  the new version in the board's `HELLO` reply.

The service runs as the installing account, as the core does, with the right to
listen on port 80, `plugdev` for the board's bootloader, and no other privilege.
For development without Bluetooth, `navbridge-helper --listen IP:PORT` serves
the page at that address, to any address that reaches it. `CACHE_DIRECTORY`
names another folder for the archives it receives.

## CarPlay (wireless)

Native CarPlay, with Apple's MFi authentication coprocessor on the board's I²C:
the module's SDA0/SCL0 (pins 82 and 80), which a CM4 (`dtparam=i2c_vc=on`,
GPIO44/45 behind the i2c0 mux) and a CM5 (`dtparam=i2c_csi_dsi0=on`, RP1's
i2c6 on GPIO38/39) both show as `/dev/i2c-10`, at 0x10. core.toml's
`[carplay]` names the bus and the address (`mfi_bus`, `mfi_address`); without
an address the core tries 0x10, then 0x11. `services/carplay` has its bottom
layers: the coprocessor
(certificate and challenge signatures; on a CM5 board the chip answers at 0x10
with protocol 3.0, a 608-byte certificate and 64-byte signatures, as the ignored
test `live_coprocessor_on_the_default_bus` shows), and iAP2: its link
(`iap2::delivery`: the detect marker, the SYN exchange in which the accessory
takes the iPhone's limits, and numbered, acknowledged, retransmitted packets,
without I/O), the control session's messages, authentication, identification
(the car's Bluetooth and wireless CarPlay transports), and the hotspot's network
for the iPhone (`iap2::accessory`).

The board has no USB port for phones, so CarPlay is wireless. With
`[carplay] enabled`, the Bluetooth service offers the accessory's iAP2 service
(`00000000-deca-fade-deca-deafdecacaff`) and a CarPlay one beside Android
Auto's, and, while wireless mode is on, calls a paired iPhone (one that lists
its own iAP2 service, `...cafe`) on that service instead of its hands-free or
headset service.
Either way the RFCOMM link goes to `carplay::bluetooth::serve`, which runs iAP2
over it with the coprocessor and answers the iPhone's
RequestAccessoryWiFiConfigurationInformation with the hotspot's name,
password, WPA2 and channel. As for Android Auto, if a GNSS receiver is
connected when the iPhone connects, identification offers a location
component, fix data (GGA) and the recommended minimum (RMC), as LIVI does,
and if the I-Bus is read then, the vehicle speed data (its flag 20,
StartLocationInformation's 4). That is Apple's PASCD sentence: the time in
seconds, `C`, the gear (R in reverse, else D: the I-Bus tells no other), `0`,
the number of samples, then each sample's offset in seconds and speed in m/s,
as DiPlay-MG4 sends it, copied from a CarPlay head unit; Apple does not
publish it. An iPhone that refuses the location gets identification again
without it. Once the iPhone sends StartLocationInformation, each sentence of
the types it asked for goes as LocationInformation, until
StopLocationInformation; the core logs `the iPhone asks for the car's
position` and its first sentence, and the first I-Bus speed. Once the iPhone's
CarPlayAvailability says wireless CarPlay is available, CarPlayStartSession
sends it to the car's receiver: the
hotspot's network, its IPv6 link-local address (the hotspot profile has
`ipv6.method link-local`), port 7000, the hotspot's MAC as the car's
identifier, and the car's Ed25519 long-term public key (`carplay::keys`, made
once and kept as `carplay-key.json` beside settings.toml). The receiver
(`carplay::receiver`) listens there, is announced as `_airplay._tcp` through
avahi on the hotspot's interface. The iPhone pairs there over RTSP: pair-setup
(`carplay::pairing`: SRP-6a with the 3072-bit group, SHA-512 and the setup
code 3939 in `carplay::srp`, then both long-term Ed25519 keys, signed; the
iPhone's is kept with the car's key), and pair-verify on each connection
(X25519, signed with the long-term keys), after which the connection is
encrypted (`carplay::channel`: frames of at most 0x4000 bytes, ChaCha20-Poly1305
with HKDF-SHA512 keys, `carplay::crypto`, all on OpenSSL). The session follows
(`carplay::session`, binary property lists in `carplay::bplist`): auth-setup,
which the coprocessor signs (SHA-256 of both X25519 keys for a 3.0 chip, the
signature AES-128-CTR-encrypted). CarPlayStartSession does not offer the
mutual authentication a 3.0 chip could give: offered, the iPhone asks for it
at auth-setup (MFi4, `X-Apple-AT: 32`), which the receiver refuses, and the
session ends before the screen shows. After auth-setup come GET /info,
SETUP's event channel and timing, then SETUP's streams (`carplay::streams`),
each with a key from pair-verify's secret and its stream connection
identifier. The car answers the event
channel's requests and sends its own there (forceKeyFrame).

Android Auto and CarPlay share the decoder probe and codec preference.
When the board can decode the selected H.265, the receiver adds an empty
top-level `hevcInfo` dictionary to GET /info. If the iPhone proposes `hevc`
in the initial SETUP's `features`, the receiver acknowledges it in
`enabledFeatures`. Otherwise the receiver drops `hevcInfo` from later replies.
The screen's actual configuration record determines the decoder, either
`avcC` for H.264 or `hvcC` for HEVC, by itself or inside its MP4 sample entry
(`hvc1`, as an iPhone Air on iOS 27.2.1 sends it). This allows H.264 even after
HEVC negotiation. The receiver converts length-prefixed NAL units to Annex B
and sends them to a `VideoPipeline` of its own, which publishes into the
projection's view: `android_auto::ProjectionScreen` lends the view and its
state, so the UI sees a phone that connects, streams and leaves, while no
Android phone has it. While it is lent, the UI's keys, touches and home key go
to the iPhone instead of Android Auto (`carplay::input`): hidSendReport on the
event channel, from the knob and touch screen GET /info offers (left and right
turn the knob, up and down nudge it, select, back and home tap its buttons).
On a 4:3 panel, as for Android Auto, GET /info's screen has a view area, the
middle 640x480 of the 800x480 (`originXPixels` 80), which the iPhone draws in,
as LIVI describes a view area; the decoder publishes that part, and touches
land there, 80 columns in. When the UI reports new margins or the user changes
the codec or UI size, the receiver closes the current projection connection.
It keeps that connection registered until its streams have shut down. Once
the receiver and view have both been idle for two seconds, the iAP2
controller that started the projection sends one new
`CarPlayStartSession` over the same Bluetooth link without waiting for
`CarPlayAvailability`. The start log includes `display_change=true`.
An availability message during the pause cannot trigger an earlier start.
If an availability message arrives after the start,
the controller gives the new connection two seconds to arrive before acting
on the message. An Android takeover, a menu disconnect or turning wireless
mode off cancels the pending display restart.

A session ends when the iPhone closes it, falls silent for 10 s (it asks POST
/feedback every 2 s), or wireless mode ends. Switching wireless mode off also
stops the receiver, releases its TCP port and withdraws its mDNS announcement.
After switching it back on, the first iPhone to request a session starts a
fresh receiver. After an ordinary session loss, an iPhone can send
`CarPlayAvailability` again on its existing iAP2 link to request another
`CarPlayStartSession`. While a connection is still
open at the receiver, as a lost one waits out its silence, that start waits
for it to close; one silent for 60 s before pair-verify closes too. Each
audio stream SETUP takes
plays through core.toml's playback device, which dmix mixes with the rest
(`carplay::audio`: RTP sealed with ChaCha20-Poly1305, carrying PCM, AAC-LC or
Opus, decoded by FFmpeg). A call's stream (telephony) plays at the call volume,
as the hands-free calls do, and the two share the setting. Media (the main
high audio stream, or audioType media) plays at the level the iPhone's
POST /command duckAudio asks for while it speaks, Siri or directions, its
`volume` read in dB as LIVI reads it (-12 dB without one; an iPhone asked
-14 dB over 500 ms for a Maps prompt), until unduckAudio
brings it back; each fades over the command's `durationMs`, as the samples go
to ALSA rather than as they come, so the buffered media is not heard late.
The core logs `the iPhone turns its media down` and `brings its media back
up`. An input stream, Siri's or a call's, sends the iPhone the car's
microphone from the capture device, coded as SETUP asks
(`carplay::microphone`). While an iPhone's iAP2 link is open no phone is
called, and wireless mode's end closes it. Every step and every other message
from the iPhone is logged with the "CarPlay:" prefix. `usb` can put a wired
iPhone in its CarPlay configuration; nothing uses it. Android Auto's USB discovery leaves Apple's
devices alone.

## Next

- IBUS: battery voltage and oil temperature.
