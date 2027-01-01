# NavBridge

NavBridge is an Android Auto and CarPlay head unit for the Raspberry Pi 4 and 5
and the Compute Module 4 and 5, with a Rust backend and a separate Slint KMS
interface. Connect an Android phone directly with a USB data cable, unlock it,
and accept Android Auto setup prompts.

Wireless Android Auto works over NavBridge's own 5 GHz hotspot once the phone
is paired over Bluetooth, and a paired phone's calls play on the car's speakers
and microphone over Bluetooth hands-free (see Calls). Wireless CarPlay works
too, on a board with Apple's authentication chip, as the NavBridge CM4 has (see
[CarPlay](#carplay)): a paired iPhone starts it over Bluetooth, joins the
hotspot and shows its screen, with its sound and the car's microphone. A phone
that connects while a GNSS receiver is connected gets the car's position too
(see [GNSS](#gnss)).
At launch the display shows the connected phone's projection as soon as its
first frame is available. Until then it shows the boot splash, with the phone
link's state under it: `Waiting for a phone`, `Connecting to Pixel 10`, or
the error that stops it. In a car with its own CD changer, a **Connections**
button under it opens NavBridge's menu (see
[CD changer menu](#cd-changer-menu)). Reverse gear
takes priority, including when the app starts in reverse or no phone is
connected. Leaving reverse restores the latest projection frame automatically.

## Documentation

Browse the [NavBridge documentation](https://drzedeau.github.io/NavBridge_Docs/) online.

To put NavBridge on a Raspberry Pi, see [Install](#install).

For help with the CD changer menu, settings and updates from your phone, wireless
mode, phone pairing and the car's buttons, see [Using NavBridge in the car](docs/usage.md).

![Reverse PDC display with front and rear sensor fields](docs/screenshots/reverse-pdc.png)

## A 4:3 panel

For a 320x240 panel, choose **Video → Display** in the menu, or set
`aspect_ratio = "4:3"` in settings.toml; without one, it is 16:9. A `width` in
frontend.toml, from before, is no longer read. The panel timing is configured
in the Pi's `/boot/firmware/config.txt`.

At 4:3, every screen is laid out 320 wide. Android Auto is asked for margins of
160 columns, 80 on each side of its 800x480 picture, so that the phone draws in
the 640x480 between them, and circles stay round; the core publishes only that
part, averaged 2:1 like the 5:3 panel's. A phone in a session when the shape
changes starts that session again, to get the margins. On the 400x240 panel, 4:3
draws the layout on the left, with black on the right. CarPlay's iPhone is
told the same: it draws in a view area, the 640x480 between the margins, and
touches land there. Its session, if it started with another shape, ends for
the iPhone to start it again. A shape chosen in the menu, or as **Screen
shape** on the phone's settings page, applies at once: the running UI lays
itself out in it, and the phone's session starts again with its margins.

## Architecture

- `navbridge-core`: Android Open Accessory USB discovery, GAL version exchange,
  TLS 1.2 peer verification, protobuf channel negotiation, keyboard input, night
  sensor, audio/video focus, H.264 and H.265 decoding, ALSA audio, GPSD, the I-Bus and
  system metrics.
- `navbridge-ui` displays projection, reverse camera frames and PDC distances, and forwards phone input.
- `navbridge-helper` serves the settings and update page to a phone that shares
  its connection over Bluetooth (see [Settings and updates on your phone](docs/usage.md#settings-and-updates-on-your-phone)).
  It writes the board's firmware itself, and starts `navbridge-update.service`,
  which runs only then, to install a new NavBridge as root.
- Bounded JSON-lines IPC carries commands and snapshots through a Unix socket.
  Video uses a generation-aware frame file beside the socket
  (`/run/navbridge/video.rgba`, open only to the services' group) rather than
  JSON. See [architecture](docs/architecture.md).
- Projection is H.264 or H.265, by default the one the board decodes in
  hardware, at 800x480, averaged
  2:1 (area scaling, with full chroma) to the 400x240 panel. Every picture is decoded, but of those that queue up while decoding
  lags, only the newest is scaled and shown.
  FFmpeg normalizes full/limited color range. The phone is asked for 60 fps;
  the size of its interface is configurable.
  The Pi 4 / CM4's hardware H.264 decoder (`h264_v4l2m2m`) is used when
  present; the Pi 5 / CM5 has none and decodes H.264 in software. H.265
  decodes on the HEVC hardware of the Pi 4 and 5 and their CMs
  (`rpi-hevc-dec`, through Raspberry Pi FFmpeg's DRM hwaccel), else in
  software. On a CM5, decoding, scaling and publishing 800x480 at 60 fps
  takes about 14% of one core with H.265 in hardware, against about 25% for
  H.264 and 34% for H.265 in software. On a CM4, each picture from the V4L2
  H.264 decoder is copied out of its buffers before scaling, which reads them
  slowly: 19 ms a picture from them, against 1.5 ms for the copy and 3.4 ms
  from it, about 39% of one core at 60 fps in all.
- A dedicated USB reader uses 16 KB transfers and a bounded queue. The session
  worker handles replies without interrupting reads. USB unplug/error clears
  decoder, playback and capture state; a new connection negotiates fresh TLS
  and media sessions. The ADB interface is excluded.
- Stopping the core (SIGTERM or SIGINT) first asks the phone to end its
  session; a second signal exits at once. A phone left in accessory mode by an
  earlier run is reset at startup, so its first session starts cleanly.

## Install

There are two ways to install NavBridge on 64-bit Raspberry Pi OS Lite:

1. **[Install the latest release](#install-the-latest-release-recommended)**
   (recommended). It is ready to run, with nothing to compile.
2. **[Build it from source](#build-from-source-for-development)**. This is for
   developing NavBridge, and not recommended for everyday use.

Wireless mode is on as shipped, so once NavBridge runs, the Pi's Wi-Fi is its
own hotspot and no longer on your home network. The
[installation guide](docs/installation-lite.md) says how to reach the Pi then,
or how to keep the home Wi-Fi, and covers updates and the services.

### Install the latest release (recommended)

On Raspberry Pi OS Lite Trixie, with the Pi online, as your normal user:

```bash
cd ~
curl -fLO https://github.com/DrZedEau/NavBridge_App/releases/latest/download/navbridge-trixie-arm64.tar.gz
tar -xzf navbridge-trixie-arm64.tar.gz
cd navbridge
./scripts/install_systemd.sh
```

Then restart the Pi with `sudo reboot`, and NavBridge starts. The archive is
also on the [releases page](https://github.com/DrZedEau/NavBridge_App/releases).

### Build from source (for development)

On Raspberry Pi OS Lite, Bookworm or Trixie:

```bash
cd ~
git clone https://github.com/DrZedEau/NavBridge_App.git
cd NavBridge_App
./scripts/install_build_deps.sh
./scripts/build_kms.sh
./scripts/run_kms.sh
```

`run_kms.sh` runs the build without installing it, and
`./scripts/install_systemd.sh` installs it as a service.

Build as your normal user. On Raspberry Pi OS the build enables
`navbridge-core/rpi-ffmpeg` and `navbridge-ui/direct-kms`; Raspberry Pi FFmpeg
has additional pixel formats that require this compatibility feature, which
`build_kms.sh` finds in its headers. The runner requests sudo for KMS/input and
uses private temporary configuration. Stop another running NavBridge instance
before starting it.

### Development on a Debian or Ubuntu PC

The same scripts work on a Debian or Ubuntu desktop, such as Kubuntu 26.10 on
x86-64, with the UI in a window:

```bash
./scripts/install_build_deps.sh
./scripts/build_kms.sh
./scripts/run_desktop.sh
```

`install_build_deps.sh` asks apt for this release's runtime library names, adds
your account to `plugdev` (phones) and `dialout` (the I-Bus board) if needed,
which takes effect at your next login, and installs udev rules: Android phones,
and the I-Bus board, which ModemManager then leaves alone. With stock FFmpeg,
`build_kms.sh` builds the UI with both the window (`navbridge-ui/desktop`) and
the KMS backend. `run_desktop.sh` runs both as your account and sends sound
through the desktop's default device; `--codec` uses core.toml's USB codec
instead. `--800x480` draws the UI twice as large, at 800x480, and the core then
publishes Android Auto's video at its full 800x480 instead of downscaling it
(frontend.toml's `scale = 2`; the panel keeps `scale = 1`). `--320x240` lays the
UI out for a 4:3 panel, and `--640x480` draws that twice as large; either runs
with a copy of settings.toml, so settings changed then are not kept. A phone plugged into
the PC starts Android Auto as on the Pi. Wireless mode switches `wlan0`
(core.toml's `[wireless] interface`), which most PCs do not have. For the
settings page, run `target/release/navbridge-helper --socket PATH --listen
127.0.0.1:8080` beside it, with the socket_path that `run_desktop.sh` gave the
core (`$XDG_RUNTIME_DIR/navbridge-run.*/core.sock`): the page is then at that
address, which the window shows until it is open. `run_kms.sh` refuses to start inside the desktop,
which owns the display, and `install_systemd.sh` refuses to take tty1 from a
display manager unless given `--force`, for a dedicated kiosk PC.

| Script | Purpose |
| --- | --- |
| `install_build_deps.sh` | Rust, native build/runtime packages and udev rules. |
| `build_kms.sh` | Build binaries and a complete release archive. |
| `run_kms.sh` | Run the local build on the display (KMS); clean up both processes together. `--detach` runs it in the background. |
| `run_desktop.sh` | Run the local build in a window on a desktop PC. |
| `install_systemd.sh` | Deploy existing binaries, runtime packages, udev rules, three services, the update service that the phone's page starts, and the boot splash. Never builds. The services start at the next boot, so an SSH session over Wi-Fi stays up; `--start` starts them now. `--no-splash` leaves the splash out. |
| `reset_config.sh` | Load this version's default configuration files into an installed NavBridge, keeping the ones replaced. `--dry-run` shows what would change. |
| `install_runtime_deps.sh` | Runtime packages, GPSD and udev rules only; on a Pi, also the clock from GNSS (chrony). |

See the [installation guide](docs/installation-lite.md) for systemd and for
publishing a release.

## Configuration

Every setting is in these TOML files: the display has no settings screen.
Edit them and restart the app. For the installed services, run
`sudo systemctl restart navbridge-core navbridge-ui`. The CD changer menu (see
the I-Bus) and the settings page on the phone also change settings.toml's
choices while the core runs, and write the file again.

| File in source checkout | Installed location | Controls |
| --- | --- | --- |
| `config/settings.toml` | `/var/lib/navbridge/settings.toml` | Colours, reverse view and the PDC's car, automatic board display selection, wireless mode, preferred paired phone, audio levels, GNSS rate, and the projection's UI size, codec and aspect ratio |
| `config/core.toml` | `/opt/navbridge/config/core.toml` | Projection, hardware devices, I-Bus buttons, shutdown and car clock, and hotspot interface |
| `config/frontend.toml` | `/opt/navbridge/config/frontend.toml` | Display scale, fullscreen and optional PDC artwork |
| `config/keyboard.toml` | `/opt/navbridge/config/keyboard.toml` | Keyboard bindings |

An update keeps the installed files, so one from an older version can hold a key
or a value that the new app stops at. `./scripts/reset_config.sh` replaces all
four with the defaults, prints each setting that differed, and keeps the old
files in `/var/backups/navbridge`. This includes the choices made in the menu;
`./scripts/reset_config.sh core frontend keyboard` leaves those.

Both source launchers use the checkout's settings.toml. The installer preserves
existing preferences. A manually launched core accepts `--settings PATH` and
otherwise reads the installed settings file. For example, set
`reverse_view = "camera"` to display a camera in reverse, `"pdc"` for the
parking sensors, or `"none"` to keep projection visible. `theme` is the
interface's colour, and the splash's: `"amber"`, the default, `"blue"` or
`"red"`. The CD changer menu and the phone's settings page have it as **Theme**,
under **Video**.

From `config/core.toml`, whose comments explain every setting:

```toml
socket_path = "/run/navbridge/core.sock"
snapshot_interval_ms = 500

[projection]
decoder = "auto"
left_hand_drive = true

[ibus]
enabled = true
device = "/dev/serial/by-id/usb-NavBridge_NavBridge_CM4_MCU-if00"

[wireless]
interface = "wlan0"
channel = 36

[audio]
enabled = true
playback_device = 'plug:SLAVE="dmix:CARD=CODEC,DEV=0"'
capture_device = 'plug:SLAVE="dsnoop:CARD=CODEC,DEV=0"'
```

`[wireless]` names the Wi-Fi interface that becomes the hotspot for wireless
Android Auto, and its 5 GHz channel: 36, 40, 44 and 48 need no radar detection,
and which others an access point may use depends on the country. A hotspot
created earlier moves to a changed interface or channel at its next start,
keeping its name and password; the core logs `the hotspot follows core.toml`.

`[projection]` sets `decoder` for both Android Auto and CarPlay.
`left_hand_drive` applies to Android Auto. Older versions of
core.toml have these keys in `[android_auto]`,
where they are still read, and the core logs that they now go in
`[projection]`; a key set in both takes `[projection]`'s.

`ui_size` in settings.toml, which **Video → UI size** in the menu sets, is how
large the phone draws its interface: Normal without one. The video stays
800x480.

| `ui_size` | Android Auto | The size CarPlay's screen is said to have |
| --- | --- | --- |
| `"small"` | 140 DPI | 172 x 103 mm |
| `"normal"` | 160 DPI | 151 x 91 mm |

CarPlay takes no DPI: it draws its interface smaller on a larger screen. The
core logs `CarPlay: the screen's size, by the UI size` when the iPhone asks. A
`dpi` in core.toml or settings.toml, from before `ui_size`, is no longer read.

`video_codec` in settings.toml, which **Video → Codec** in the menu sets, is the
video codec the phone is asked for: `"h264"`, which every phone encodes,
`"h265"`, or `"auto"`, the default. Auto asks for the codec the board
decodes in hardware, looked for when the first phone connects: H.264 where it
can, as on the Pi 4 / CM4, else H.265, as on the Pi 5 / CM5. With none, or
with `decoder = "software"`, it asks for H.264, which FFmpeg decodes faster in
software. Auto skips a failed hardware decoder until the core restarts.
A `codec` in core.toml, from before, is no longer read.

When H.265 is selected and FFmpeg can decode it, NavBridge offers HEVC
alongside H.264. The iPhone can still choose H.264. The core logs the
preference and offer under `projection video codec requested`. To verify the
actual stream, look for `CarPlay: the screen's codec` or `Android Auto video codec`.

`decoder = "auto"` tries the board's hardware decoder for the codec first: for
H.264 the Pi 4 / CM4's, for H.265 the HEVC one of the Pi 4 and 5. It falls back
to FFmpeg's software decoder when there is none, as for H.264 on the Pi 5 /
CM5; it also falls back for the rest of the run if the hardware decoder fails
or returns no frame for 30 pictures, then asks the phone for a keyframe. `decoder =
"software"` never tries the hardware one. The core logs the decoder it uses.

The core always asks the phone for 60 fps; an `fps` line left in an older
core.toml is ignored. Android Auto's frame-rate wire value for 60 fps is 1 (30
fps is 2), verified on the Pixel/CM5 during live comparison. Older AASDK
definitions reverse these values. CarPlay is asked through `maxFPS`: on the
car's CM4, an iPhone's map shows about 56 fps while dragged (29 when asked for
30). The frontend loads each frame as soon as the core
publishes it (inotify on `/run/navbridge`) and shows it at the panel's next refresh.
Measured animation rates can be below the requested maximum, especially when
the phone reduces updates for static screens. For a frontend update-rate log
every 5 seconds, start with `NAVBRIDGE_FRAME_STATS=1 ./scripts/run_kms.sh`.

Restart after editing projection settings in core.toml. Changing **Video → Codec**,
**Video → Display** or **Video → UI size** in the menu restarts the active
projection and saves the preference. For CarPlay, NavBridge waits two seconds
after the old streams close and the screen is released, then requests a new
session over the iPhone's existing Bluetooth link. The iPhone determines how
quickly video resumes.

Audio defaults use the stable
ALSA card name `CODEC`: 48 kHz stereo music, 16 kHz mono speech/system streams
and 16 kHz mono microphone. ALSA `plug` performs conversion and `dmix` mixes
playback. HDMI card numbering does not affect selection. Acoustic echo
cancellation is not implemented.

For development, `head_unit_server = "127.0.0.1:5277"` in `[android_auto]` runs
the session over TCP while no phone is plugged in by USB, the transport that
wireless Android Auto uses. On the phone, enable Android Auto's developer
settings (tap the version 10 times), choose **Start head unit server** in its menu
and turn on wireless debugging. On the Pi, after `sudo apt install adb`, run
`adb pair` and `adb connect` with the addresses the phone shows, then
`adb forward tcp:5277 tcp:5277`. The core tries the server every 5 seconds.

Optional paired `certificate` and `private_key` PEM paths in `[android_auto]`
replace the built-in accessory identity. The phone certificate chain is checked
against the Google Automotive Link CA.

Unknown settings in core.toml are rejected, so a misspelled key stops the core
with an error instead of being silently ignored; frontend.toml's stop the UI in
the same way. In settings.toml and keyboard.toml, an unknown key is ignored:
check its spelling if a change does nothing.

Android USB rules cover AOA, any device that shows a file-transfer (MTP or PTP)
or ADB interface, whoever made it, and common phone vendors. For a phone that
shows neither and whose vendor is absent from
`packaging/70-navbridge-android.rules`, add an equivalent vendor rule, reload
udev and replug the phone. A phone-like device that cannot be opened or does not
support AOA is skipped until it is replugged, so it cannot hide a phone on
another port. Audio, Arduino and GNSS interfaces are not probed as phone
accessories, and Apple's devices are left to CarPlay: an iPhone shows a PTP
interface, but Android Auto never opens it.

## Keyboard

Bindings live in `config/keyboard.toml`. The keyboard acts at all times, as on
a PC; in the car, the car's buttons act alongside it (see The car's buttons).

| Key | Action |
| --- | --- |
| Arrows, W/D | Navigation (W = up, D = right) |
| Enter/Space | Select |
| Backspace | Back on the phone |
| Escape/Home | Phone home |
| N / B | Next / previous track |
| V | Voice assistant (Siri in CarPlay) |
| A / E | Answer / end or reject a call (phone-dependent; the call's audio plays in the car, see Calls) |
| H | Phone home, as Escape/Home |
| M / S | Open the navigation app / the media screen |
| P | Pause or resume music (the phone knows which) |
| Page Up / Page Down | Day / night mode, until the low beam next goes on or off |
| Ctrl / Alt | Parking brake on / off: Android Auto's driving restrictions off / on |
| Q | Quit |

In Android Auto, Up/Down switch focus sections; Left/Right step through items
using rotary input. Enter selects and Backspace goes back.

Night mode starts in day mode and survives phone reconnects until the core
restarts. While the I-Bus is read, it follows the headlights: night when the
low beam comes on, day when it goes off. The keys or a car button still switch
it until the low beam next changes.

Android Auto gets the parking brake and a driving status: no driving
restrictions while the parking brake is on, so the keyboard, long lists and
settings work; all of them while it is off. While the I-Bus is read, the
parking brake is the car's handbrake, and a speed above 0 km/h restricts
whatever the handbrake says; the I-Bus's 0 km/h alone is anything under 2 km/h,
such as creeping in traffic, so it never unlocks by itself. Until the first
Ctrl or Alt after the core starts, or until the cluster first reports the
handbrake, the car counts as moving, as the phone otherwise assumes. The state
survives phone reconnects like night mode. The phone can still restrict itself
when it notices it is moving.

On the Pi's own display, Ctrl, Alt and Backspace held together quit the UI.
Projection takes single-finger touches and left-mouse drags in the same
coordinates. The reverse view blocks phone input.

## I-Bus

The carrier board's microcontroller (the NavBridge CM4's STM32C071) hears the
car's I-Bus (BMW E46 and E85 electrics), decodes it, and tells the Pi over USB
serial what happens in the car, by name, one line each: `EVT IGN state=on`,
`EVT BTN name=knob_right phase=press steps=2`. This is the board's protocol 1,
which NavBridge_CM4's `firmware/protocol.md` gives. The core reads `[ibus]
device` in core.toml, the board's stable `/dev/serial/by-id/` name
(`usb-NavBridge_NavBridge_CM4_MCU-if00` by default), says `HELLO 1` at each
opening of the port, and reopens it whenever the board is unplugged and back.
The board replies with its firmware and what it has (`OK HELLO proto=1
fw=v0.5 board=cm4 caps=pdc,clock,menu,changer,monitor`), which the core logs
as `the board's microcontroller speaks protocol 1`, then sends each reading as
it is, and each change from then on. A firmware from before protocol 1 answers
`ERROR unknown command`: the core logs `the board's firmware is from before
protocol 1`, and reads nothing from it until the firmware is updated. The
phone's settings page cannot update one that old: use NavBridge_CM4's
[flash script](https://github.com/DrZedEau/NavBridge_CM4/blob/main/scripts/README.md).

The core includes the cluster's readings in its IPC snapshot. NavBridge's screen
shows none of them. Only the speed is used for now: for the phones and their
driving restrictions (below), and to tell whether the car moves.

| Reading | Board event | Notes |
| --- | --- | --- |
| Speed | `EVT SPEED kmh=` | In steps of 2 km/h |
| Engine | `EVT SPEED rpm=` | In steps of 100 rpm |
| Coolant, Outside | `EVT TEMP` | °C |
| Range | `EVT OBC range=` | km left, from the cluster's on-board computer |
| Consumption | `EVT OBC consumption=` | Its average consumption 1, L/100 km |

The on-board computer sends its values as the text it would show: all of them
as the ignition comes on, then from time to time. Range and consumption hold
until it sends them again, and are unknown while it shows dashes, or in miles or
mpg (the board sends `-`). The ignition (`EVT IGN`) going off clears the speeds
and starts the shutdown (see Shutdown). The CD changer emulator's state
(`EVT CHANGER`) is `real` when the car has its own CD changer, which keeps the
emulator off: the UI then has its own menu (see
[CD changer menu](#cd-changer-menu)).

A changed reading goes out at once, in a snapshot of its own. How often one
changes is up to the cluster: it sends road and engine speed every 2 seconds,
and NavBridge does not ask for them sooner.

Each reading holds until the board says otherwise; speed and engine speed are
unknown while the ignition is off, and every reading is while the board is not
connected.

Android Auto gets the speed too: a phone connecting while the I-Bus is read, or
a GNSS receiver is connected, is offered a speed sensor. It gets the GNSS fixes'
speed, and the I-Bus's readings (each snapshot: twice a second, and at each
change) while no fix
under 2 seconds old gives one, as without a fix or a receiver. The core logs
`Android Auto uses the car's speed` when the phone takes it, then `Android
Auto's speed comes from GNSS fixes` or `from the I-Bus` at each change.

CarPlay gets it the same way: an iPhone connecting while the I-Bus is read is
offered the car's speed, and gets the I-Bus's readings, at each snapshot, while
no fix under 2 seconds old gives one; with a fix, the iPhone has the
receiver's speed in its sentences. The core logs `CarPlay: the iPhone gets the
I-Bus's speed` with the first one.

The driving restrictions lift only while the car stands still with the
handbrake on (see Keyboard). Standing still is the I-Bus's 0 km/h, not the
fixes' speed, which wanders while the car stands. The cluster reports the
handbrake in its sensor status (`13`, the first data byte's lowest bit)
whenever it changes and every 8 seconds while the engine runs; the core logs
`handbrake` with each change. With the key in position 1 the cluster reports
the handbrake as off, so Android Auto stays restricted until the ignition is
on. While the I-Bus is read, the parking brake keys and buttons do nothing.

The same sensor status gives reverse gear (the second data byte's high half,
`1` in reverse), with a manual gearbox as with an automatic one: tested in a
car with a manual gearbox. The core logs `reverse gear` with each change. What
the display shows depends on `reverse_view` (see [Reverse](#reverse)).

### Reverse

Set `reverse_view` in settings.toml to choose the display in reverse:

- **None**: nothing; the screen stays as it is, and keys and taps
  act as ever.
- **Camera**: the reverse camera, the whole screen, through a USB 2.0 video
  grabber for an analog camera. The core runs the camera only while this is
  chosen, and streams it only in reverse, so that it starts within a picture or
  two. It takes the first USB capture device (`/dev/v4l/by-id/usb-*-video-index0`),
  or the one `[camera] device` names in core.toml, and looks for it again every
  2 seconds while it is missing. It reads YUYV or UYVY, as grabbers such as the
  UTV007 ("EasyCap", `usbtv`), the STK1160 and MacroSilicon's UVC ones give; one
  offering only MJPEG is refused. Of an interlaced picture only the top field
  is shown. The page shows no text but `No camera connected`, while there is
  no camera it can use; it stays black while one starts. The core logs
  `reverse camera found`, and `reverse camera unavailable` with the reason.
- **PDC**: the park distance control. The car, seen from above with its front
  to the left, is a line drawing in the theme's colour; around each bumper,
  four fields, one per sensor, each with a band where the sensor sees
  something, nearer the car the closer it is: yellow from 60 cm, orange from
  30 cm, red closer. No distances are written. The fields show only while
  the PDC answers, so that a silent one never looks like a clear road.
  The PDC module (`60`) gives its distances only when asked, and the board's
  firmware asks it: the core sends the board `PDC ON` while Reverse is PDC
  (again at each `HELLO`, as the board forgets it when the port closes) and
  `PDC OFF` otherwise, and logs `told the board whether to ask the PDC in
  reverse`. With `PDC ON`, the firmware asks the PDC itself while the
  car is in reverse, as BlueBus does (`3F 03 60 1B`, from the diagnosis
  address, four times a second), and stops at the end of reverse or when the
  port closes; the core only reads the distances, which the board sends
  while it asks (`EVT PDC state=asking fl= flc= frc= fr= rl= rlc= rrc= rr=`),
  in cm up to 150 at a field's edge, 255 for nothing seen. A firmware
  without `pdc` in its `caps` is not asked, and the page shows the car
  alone. The units are BlueBus's; they have not been checked in a car yet.

  `car_model` chooses the drawing. The E85 (Z4 Roadster), E86 (Z4 Coupé),
  E46 (3 Series), E38 (7 Series), E39 (5 Series) and E83 (X3) each have
  their own, built into the UI from `crates/ui/ui/cars/e85.svg` and so on.
  For other cars there are five body types, each with its own drawing:
  Compact (a five-door hatchback), SUV, Coupe (a two-door fastback), Sedan
  and Touring (an estate) (`compact`, `suv`, `coupe`, `sedan` and
  `touring`, from `crates/ui/ui/cars/compact.svg` and so on). Sedan is the
  default; a settings.toml from before that has
  `default` reads as Sedan. `pdc_car` in frontend.toml names an SVG drawn
  in place of whichever car is chosen. Every drawing is seen from above, front
  to the left, as lines on a transparent background, 512 by 248 for the
  car to fill its place; the page draws every line in the theme's colour.
  A drawing made front up, 248 by 512, goes in turned a quarter to the left
  inside the SVG (`<g transform="translate(0 248) rotate(-90)">` around
  it), as the built-in ones are.

With Camera or PDC, the reverse page covers every screen and takes no keys or
taps except day/night and the parking brake; it goes when the gearbox leaves
reverse.

The light module (`D0`) reports the lamps, which the board sends as `EVT
LIGHTS`, and night mode follows the low beam (see Keyboard); the core logs
`night mode follows the headlights` with each change.
With `RUST_LOG=debug`, the core logs each line it sends the board, each
reading that changes and, once each, the events it does not use.
The systemd service reads the port through the `dialout` group.

### The car's buttons

While the core reads the I-Bus, NavBridge acts on the car's buttons itself:
the radio panel's presets, arrows, MENU, CLOCK and tape direction keys, its
knob, and the steering wheel's buttons. The board sends each by the name
`[ibus.buttons]` gives it (`EVT BTN name=knob_press phase=press steps=1`), and
the UI acts on each as on the key of the same action.
`[ibus.buttons]` in core.toml says what each button does, with the action
names of keyboard.toml. The shipped table, the built-in one too, with the
frames the board decodes; each command does the same in CarPlay:

| Button | Press frame | Command | In Android Auto and CarPlay |
| --- | --- | --- | --- |
| Preset 1 | `F0 .. .. 48 11` | `voice_assistant` | The assistant (Siri) |
| Preset 2 | `F0 .. .. 48 01` | `back` | Back on the phone |
| Preset 3 | `F0 .. .. 48 12` | `open_maps` | The navigation app |
| Preset 4 | `F0 .. .. 48 02` | `open_media` | The media screen |
| Preset 5, 6 | `F0 .. .. 48 13`, `03` | `up`, `down` | Another region (NavBridge: previous, next) |
| >, < | `F0 .. .. 48 00`, `10` | `next_track`, `previous_track` | Next, previous track |
| MENU | `F0 .. .. 48 34` | `phone_home` | Android Auto's launcher, CarPlay's home screen |
| CLOCK | `F0 .. .. 48 07` | None | Nothing, until `[ibus.buttons]` gives it a command |
| Tape direction | `F0 .. .. 48 14` | `play_pause` | Pause or resume |
| Knob press | `F0 .. .. 48 05` | `select` | Click (NavBridge: open) |
| Knob turn | `F0 .. .. 49 xx` | `left`, `right` | The previous or next item, one per detent |
| Wheel +, − | `50 .. .. 3B 01`, `08` | `next_track`, `previous_track` | Next, previous track |
| Wheel send/end | `50 .. .. 3B 80` | `voice_assistant` | The assistant |
| Wheel R/T | `50 .. .. 3B 40` | `answer_call` | Answers a call |

- A button acts when it is pressed, once, also for buttons the UI passes to
  Android Auto; holding it or letting it go does nothing more for now.
- Each detent of the knob is one Left or Right.
- Telephone, AM, FM, MODE, RADIO, TONE, SELECT and INFO switch the screen on
  the board, which keeps them: they have no name in `[ibus.buttons]` and
  cannot be bound.
- Three commands send Android Auto further keys, and CarPlay nothing:
  `phone_music`, `phone_app_switch` and `phone_tel` (see Android Auto's
  commands, as tested). Six more, which a Pixel ignored, were taken out:
  `phone_menu`, `phone_contacts`, `phone_calendar`, `phone_settings`,
  `phone_notification` and `phone_radio`. A core.toml that still names one
  stops the core at start; `phone_key_<code>` sends any of their keys.
- `phone_key_<code>` sends any key by its Android or Android Auto code, such
  as `phone_key_2` (SOFT_RIGHT) or `phone_key_65544` (TURN_CARD), and the car
  then also tells the phone it has that key, for trying the keys that have no
  name here. It is for `[ibus.buttons]` alone, not keyboard.toml.

The buttons act only while the screen shows NavBridge's picture: the board
switches the picture itself, and sends the buttons only while it shows the
Pi's; under the factory navigation's, they are for the navigation and the
radio. It says which picture shows (`EVT RGB source=rpi`, or `nav`) after
`HELLO`, then at each change, and the core logs `the display's picture`.
Readings count whatever the picture: the ignition off (`EVT IGN state=off`)
still shuts the Pi down (see Shutdown).

The board starts on the navigation's picture. With `auto_switch = true`, the
core sends it `RGB RPI` after its first `HELLO` since the core started, and
logs `asking the board for NavBridge's picture`; the board replies `OK RGB
source=rpi`. A port that comes back later, as when the board is unplugged,
gets nothing. Its firmware types no keys, so a USB keyboard acts alongside the
car's buttons without any of them acting twice.

The phone's own way back to the car's screen, Android Auto's exit or
CarPlay's Car tile (or back on CarPlay's home screen), switches to the
navigation's picture: the core logs `the phone asks for the car's own screen` and sends
the board `RGB NAV`, whatever `auto_switch` says. The phone keeps running:
Android Auto gets its screen back at once and restarts its launcher, and
CarPlay keeps its own, so the telephone button or the CD changer menu's AA -
CarPlay shows the phone again. In a car with its own CD changer, the screen
stays on the Pi's picture and shows the UI's menu instead, whose AA - CarPlay
shows the phone again.

With `set_car_clock = true` in core.toml's `[ibus]`, the default, the core
sets the car's clock once each time it starts: as soon as the board is
connected, its firmware has `clock`, and the Pi's clock is synchronized (see
[GNSS](#gnss)), so that a Pi that started with the wrong time does not pass it
on to the car. It sends the board the Pi's local date and time, 24-hour, as it is
when the line goes: `TIME 2026-11-26 19:45:30`. The board's firmware puts it
on the car's I-Bus for the car's clock; the seconds let it wait for the next
minute, as the car's clock takes hours and minutes. The core logs `asking the
board to set the car's clock` with the line, `the board sets the car's clock
at the next minute` with the board's reply (`OK TIME at=2026-11-26T19:46
wait=30`), then `the car's clock was set` (`EVT CLOCK result=sent`), or a
warning when the board's I-Bus queue was full (`result=busy`). With
`set_car_clock = false`, the car's clock is left alone.

With `RUST_LOG=debug`, the core logs `I-Bus button` with each one, pressed,
held or released.

### Android Auto's commands, as tested

Each command was sent to the core as the UI sends it, and the phone's picture
compared before and after: a Pixel 10 on wireless Android Auto, with Spotify
playing, on 13 December 2026. The commands that did nothing were tried on the
launcher, the dashboard, Google Maps and Spotify, then taken out of NavBridge;
`phone_key_<code>` still sends their keys.

| Command | Key sent | What the phone does |
| --- | --- | --- |
| `up`, `down` | DPAD_UP, DPAD_DOWN (19, 20) | The focus moves to the region above or below |
| `left`, `right` | ROTARY_CONTROLLER (65536), −1 or +1 | The focus moves to the previous or next item |
| `select` | DPAD_CENTER (23) | Presses the focused item |
| `back` | BACK (4) | Back a screen |
| `home`, `phone_home` | HOME (3) | The launcher, the grid of apps (not the dashboard) |
| `phone_app_switch` | APP_SWITCH (187) | The launcher, as `phone_home` |
| `open_maps` | NAVIGATION (65538) | The navigation app |
| `open_media` | MEDIA (65537) | The media app's now-playing screen |
| `phone_music` | MUSIC (209) | The media app's now-playing screen, as `open_media` |
| `phone_tel` | TEL (65540) | The phone app's recent calls, without calling |
| `play_pause` | MEDIA_PLAY_PAUSE (85) | Pauses or resumes |
| `next_track` | MEDIA_NEXT (87) | The next track |
| `previous_track` | MEDIA_PREVIOUS (88) | Back to the track's start; again within a few seconds, the previous track |
| `voice_assistant` | SEARCH (84) | The assistant (Gemini) |
| `answer_call` | CALL (5) | Answers a ringing call; with none, the phone app's recent calls |
| `end_call` | ENDCALL (6) | Declines a ringing call, or hangs up; with none, nothing |
| `night_mode`, `normal_mode` | Night mode, not a key | Night or day colours |
| `phone_menu`, taken out | MENU (82) | Nothing |
| `phone_contacts`, taken out | CONTACTS (207) | Nothing |
| `phone_calendar`, taken out | CALENDAR (208) | Nothing |
| `phone_settings`, taken out | SETTINGS (176) | Nothing |
| `phone_notification`, taken out | NOTIFICATION (83) | Nothing |
| `phone_radio`, taken out | RADIO (65539) | Nothing but a note, "Android Auto not available" |

### CarPlay's commands, as tested

The same, with an iPhone on wireless CarPlay, Spotify, Google Maps and Apple
Maps, on 13 December 2026. The knob first had home and back as its buttons 2
and 3, which the iPhone took for select, and up and down as relative steps,
which it ignored: they are now AC Home, AC Back and nudges, as below. With
nudges from −1 to 1, the iPhone moved the focus for a turn only at the next
key, so a press opened the item after the one highlighted: the knob now has
LIVI's form, its nudges from −127 to 127 in a pointer. Touches
on the picture worked throughout. The Car tile among CarPlay's apps, which
gives the car its own screen, has a car icon NavBridge draws: without one,
the iPhone drew a blank tile that the knob passed by.

| Command | What the core sends | What the iPhone does |
| --- | --- | --- |
| `up`, `down` | The knob's Y nudge, −127 or +127 | The focus moves to the item above or below |
| `left`, `right` | The knob's wheel, −1 or +1 | The focus moves to the previous or next item |
| `select` | The knob's button 1 | Presses the focused item |
| `back` | The knob's AC Back | Back a screen; from an app's first screen, CarPlay's apps; from its apps, its dashboard; from its dashboard, the car's own screen, as the Car tile |
| `home`, `phone_home` | The knob's AC Home | CarPlay's dashboard; again, its apps, and so on |
| `open_maps` | requestUI `maps:` | The navigation app (Google Maps here) |
| `open_media` | requestUI `nowplaying:` | The playing app's now-playing screen |
| `play_pause` | Play/Pause | Pauses or resumes |
| `next_track` | Scan Next Track | The next track |
| `previous_track` | Scan Previous Track | Back to the track's start; again at once, the previous track |
| `voice_assistant` | requestSiri, pressed then let go | Siri, the music paused while it listens |
| `answer_call` | Hook Switch | Answers a ringing call (not tried with none, as it may call back) |
| `end_call` | Drop | Declines a ringing call, or hangs up |
| `night_mode`, `normal_mode` | setNightMode | Not settled: after sunset, both maps went dark with the first `night_mode` and stayed dark after `normal_mode` |
| `phone_music`, `phone_app_switch`, `phone_tel` | Nothing | Nothing: Android Auto's keys |

### CD changer menu

The board draws a menu on the factory screen when the radio plays its CD
changer (see NavBridge_CM4's README), and the core fills its values: it sends
`MENU ON` after each `HELLO` when the firmware has `menu`. The board asks for
a section's values as it shows it (`EVT MENU_GET section=AUDIO`), and the core
answers each with `MENU VALUE`, such as `MENU VALUE CALLS +3 dB`. A choice
made there (`EVT MENU_SET key=REVERSE value=PDC`) is applied, and saved to
settings.toml; the core logs `a choice in the CD changer menu`, then sends the
value as it now is. For `REVERSE`, `BODY_TYPE`, `GNSS_RATE`, `UI_SIZE`, `CODEC`
and `THEME` the board sends `value=Next`, and the core picks the next of its own
choices:

| Section | Keys |
| --- | --- |
| SETTINGS | `REVERSE` (`reverse_view`), `BODY_TYPE` (`car_model`), `AUTO_SWITCH`, `GNSS_RATE` (`gnss_rate_hz`: 1, 2, 5 or 10 Hz) |
| AUDIO | `SPEAKERS` and `MIC` (`volume`, `microphone`), `CALLS` (`call_volume_db`) |
| VIDEO | `UI_SIZE` (`ui_size`: `Small` or `Normal`; as `DPI` with a firmware from before it), `CODEC` (`H264`, `H265` or `AUTO`), `FORMAT` (`aspect_ratio`), `THEME` (`theme`: `Amber`, `Blue` or `Red`; a firmware from before it has no such row) |
| GNSS | `FIX`, `SATS`, `LAT`, `LON` |
| SYSTEM | `MODEL`, `CPU`, `TEMP`, `RAM` |
| PHONES | `PAIRING` (seconds left, `On` opens pairing, `Off` closes it), `PHONE1` to `PHONE4` (paired phones, `Disconnect`, or `Forget` to unpair) |
| WIRELESS | `WIRELESS` (`wireless_android_auto`), `PASSWORD` (the hotspot's) |

The **IBUS** pages are the board's own: it fills them from the car's I-Bus and asks
the core for nothing.

Choosing NavBridge in the menu (`EVT MENU_OPEN`) switches the screen to the
Pi's picture, and the core brings the phone's projection back to the front.
`FORMAT` applies at once, to the running UI and the phone's session.
`GNSS_RATE` too: the core asks GPSD to set the receiver to it (`?DEVICE` with
its cycle time), and again whenever the receiver comes back at another rate.
Without a choice, the menu shows the receiver's own rate, as GPSD reports it.

The NavBridge page's **Pair phone** opens Bluetooth pairing for 2 minutes, and
shows the seconds left; a second press closes it (see
[Wireless Android Auto](#wireless-android-auto)). **Paired phones** lists the
first four paired phones by name, initially in alphabetical order. The board
refreshes the list every 2 seconds. Each row remains assigned to the same
phone. If a phone disappears, its row stays empty until you visit another
section and return. Choosing **Disconnect** ends the phone's Bluetooth
connections, calls included, and its wireless Android Auto or CarPlay session
if it has one; it stays paired. The core logs `disconnecting the phone`, then
does not call it, and turns its wireless Android Auto and its iPhone's iAP2
away, until wireless mode is next turned on. **Wireless**'s **Enable** turns wireless mode on or off at once and
saves it to settings.toml, as `wireless_android_auto`. **Password** is the
hotspot's, `-` until wireless mode has been on once.

In a car with its own CD changer, the radio plays that one and the board's
menu cannot show (`EVT CHANGER state=real`). The UI then has the NavBridge
page itself, on the Pi's picture. The splash, with the phone link's state,
gets a **Connections** button, which a press of the knob chooses. It opens four
tiles: **AA - CarPlay** and **Pair phone** on top, **Wireless** and **Paired
phones** below, with room above and below them, whose pages are the board's.
Turning the knob right goes round the tiles clockwise, as in the car's own
menus, and down a page's rows; turning it left goes back the same way. Up and
down change row, pressing the knob chooses, and Back, or a page's last row,
goes back; the core logs `a choice in the UI's menu`. Back from the tiles, or
**AA - CarPlay** while no phone streams, returns to the splash. A phone's
picture takes over as soon as it streams, and the splash is back once it has
gone. The phone's own way back to the car's screen opens the tiles, where
**AA - CarPlay** shows the phone once more.

### Shutdown

When the cluster reports the ignition off, the core shuts the Pi down at
once through systemd-logind, which the installer's polkit rule
(`51-navbridge-power.rules`) lets the service's account do; position 1 (radio)
counts as on. The core logs `ignition off`, then `shutting the Pi down: the
ignition is off`. With `shutdown_delay_s` above 0, it waits that many seconds
first, and turning the key back meanwhile, as for an engine restart, cancels
it.
`shutdown = false` in core.toml's `[ibus]` turns this off, and
`run_desktop.sh` always sets it, so the car never shuts a PC down.

The NavBridge CM4 board leaves the shutdown to NavBridge, and cuts the Pi's
power 2 seconds after the Pi has turned its 3.3 V supply off. A CM4 does so only
with a [bootloader setting](https://github.com/DrZedEau/NavBridge_CM4#compute-module).

> [!WARNING]
> The board also cuts the power once both of its I-Buses have been silent for 30
> seconds, even if the Pi still runs, which can damage the Pi's files. Keep
> `shutdown_delay_s` well under 30 seconds, and `shutdown = true` in a car.

## GNSS

A USB GNSS receiver gives the phones the car's position and speed, and the Pi
the time. GPSD, which `install_runtime_deps.sh` sets up, finds the receiver by
itself when it is plugged in, and the core takes its fixes from GPSD. A phone is
offered the position only if the receiver is there as the phone connects.
`cgps` on the Pi shows what GPSD receives.

`gnss_rate_hz` in settings.toml, which **Settings → GNSS rate** in the menu
sets, is how many fixes a second the receiver is asked for: 1, 2, 5 or 10 in the
menu. Without it, the receiver keeps its own rate.

On a Pi, `install_runtime_deps.sh` also has chrony take the time from the
receiver, as well as from the network when there is one. In the car, without a
network, the Pi's clock is right once the receiver has a fix, to about a tenth
of a second. `chronyc sources` lists the receiver as `GPS`.

## Wireless Android Auto

The phone needs Android 11 or later with 5 GHz Wi-Fi; on some phones
"Wireless Android Auto" must also be enabled in the Android Auto settings.
Wireless mode is on as shipped (`wireless_android_auto = true` in
settings.toml). The CD changer menu's **Wireless**, **Enable** turns it off
and on, or set it in settings.toml and restart the core.
The Pi creates a 5 GHz WPA2 hotspot named NavBridge-XXXX.

To pair a new phone, press **Pair phone** in the CD changer menu, whether
wireless mode is on or not. For 2 minutes, the Pi is visible over Bluetooth as
NavBridge-XXXX and accepts any phone: pick it in the phone's Bluetooth
settings and confirm there. The car's screen cannot show a code to compare,
so NavBridge checks none, whatever the way the phone pairs (a code, none, or
PIN 0000), and trusts the phone at once: any phone in range can pair while
**Pair phone** counts down. Pairing closes once a new phone has paired, or
after the 2 minutes. The core logs `Bluetooth pairing open`, `Bluetooth device
connected while pairing is open`, `Bluetooth pairing accepted: Pair phone is
open` with the method, `Bluetooth phone paired`, and `Bluetooth pairing
closed`. Outside that window, NavBridge refuses a pairing that the phone
starts (`Bluetooth pairing refused`).

A terminal on the Pi pairs phones too: open the phone's Bluetooth settings and
run `bluetoothctl`. Enter `agent KeyboardDisplay`, then `scan on`. Use
`pair <phone-address>`, compare and confirm the code on the phone and in the
terminal, then enter `trust <phone-address>`, `scan off` and `quit`.

A paired phone gets the hotspot's details over Bluetooth, joins it and starts
Android Auto over Wi-Fi. While wireless mode is on and no phone is connected,
NavBridge calls paired phones every 20 seconds, so Android Auto starts once
the phone is in range with Bluetooth and Wi-Fi on. With several paired phones, the
calls stop at the first whose Android Auto connects. While no session runs, a
phone plugged in by USB comes first.

One phone at a time has the screen and the sound. Between Android Auto and
CarPlay, it is the last one to connect, and the other waits until that session
ends (see [Every day](docs/usage.md#every-day)).

Set `default_phone` to a paired phone's Bluetooth address to call only that
phone. With this key omitted, the core tries all paired phones.

The choice is kept in `/var/lib/navbridge/settings.toml`, so the next start
brings the hotspot back. Its password is 14 letters and digits, the longest the
car's screen shows; phones get it over Bluetooth, so nobody types it. A hotspot
made by an earlier NavBridge, with a longer password, gets a new one as the core
starts (`new hotspot password, short enough for the car's screen`). At boot, the core's service waits for NetworkManager
and BlueZ. A hotspot that does not start, as when the Wi-Fi is ready a moment
after NetworkManager, is tried again 2 seconds later, then after twice as long
each time, up to 5 minutes. To start with wireless mode on whatever was saved,
pass `--wireless` to `navbridge-core` or `./scripts/run_kms.sh`. While
wireless mode is on, the Pi is off the home network and SSH drops. A computer
can join the hotspot instead, with the password from `sudo nmcli -s -g 802-11-wireless-security.psk connection show navbridge-hotspot`, and
reach the Pi at 10.42.0.1; Windows asks for a PIN first, and "Connect using a
security key instead" takes the password. To start NavBridge from SSH on the
home network, start it with `--detach` so that it keeps running without the
SSH session:

```bash
./scripts/run_kms.sh --wireless --detach
```

It checks first, showing problems such as a NavBridge already running in the
terminal, then runs in the background with its output in `/tmp/navbridge.log`.
`sudo pkill -x navbridge-core` stops it. For a debug log, start it with
`RUST_LOG=debug` in front.

For the systemd service, `sudo systemctl edit navbridge-core` and add the flag
to the core's command line:

```ini
[Service]
ExecStart=
ExecStart=/opt/navbridge/bin/navbridge-core --config /opt/navbridge/config/core.toml --wireless
```

The systemd installer adds a polkit rule so that the service, which runs as
your user, may switch the Wi-Fi; Bluetooth needs no extra permission. Log lines,
in the order a connection goes through them: `Bluetooth ready for wireless
Android Auto` (with its RFCOMM channel), `called the phone over Bluetooth`,
`the phone's Android Auto connected over Bluetooth`, `the phone has the hotspot's details`,
`wireless Android Auto phone connected`. Otherwise the warning `wireless Android
Auto setup failed` gives the reason, such as a phone that could not join the
hotspot. The call logs how long the phone took to answer (`ms`), and the
handshake how long it waited for the hotspot (`waited_ms`).

## CarPlay

CarPlay is wireless only: a USB cable to an iPhone does not start it. It shares
the hotspot, the pairing and the switch (`wireless_android_auto`) of wireless
Android Auto: pair the iPhone with **Pair phone**, as above.

It needs Apple's MFi authentication chip, which the NavBridge CM4 board has.
Without the chip, an iPhone pairs but CarPlay does not start, and the core logs
`CarPlay over Bluetooth ended` with `no MFi coprocessor answers on /dev/i2c-10`.
The chip's I2C bus is off on a new Raspberry Pi OS. NavBridge_CM4's
[setup script](https://github.com/DrZedEau/NavBridge_CM4/blob/main/documentation/setup.md)
turns it on in `/boot/firmware/config.txt` and loads the `i2c-dev` module:

| Compute Module | Line in config.txt |
| --- | --- |
| CM4 | `dtparam=i2c_vc=on` |
| CM5 | `dtparam=i2c_csi_dsi0=on` |

The account that NavBridge runs as has to be in the `i2c` group, as Raspberry Pi
OS's first user is. `[carplay]` in core.toml has the settings:

| Key | As shipped | Meaning |
| --- | --- | --- |
| `enabled` | `true` | `false` turns CarPlay off and leaves wireless Android Auto on. In a core.toml from before, without this key, CarPlay is off |
| `mfi_bus` | `"/dev/i2c-10"` | The chip's I2C bus, the same on a CM4 and a CM5 |
| `mfi_address` | `0x10` | The chip's address on it. Without this key, 0x10 and then 0x11 are tried |

The iPhones' pairing keys are in `carplay-key.json`, beside settings.toml.

## Calls

Android Auto shows calls, and the phone sends their audio over Bluetooth to a
hands-free device: bluez-alsa, which the installer runs for the hands-free
profile only (`/etc/systemd/system/bluealsa.service.d/navbridge.conf`), not for
the phone's media. While it runs, Android Auto is offered the car's Bluetooth
for calls, and the core plays each call: the caller on the codec's speakers,
through the same `dmix` as Android Auto, and the codec's microphone to the
caller. The core logs `a call's audio plays in the car` with the codec and
rate, and `the call's audio ended`.

- The phone has to be paired with NavBridge's Bluetooth, as for wireless
  Android Auto, and allowed *Phone calls* for it (the phone's Bluetooth
  settings). **Pair phone** and `bluetoothctl` pair it whether wireless mode
  is on or not.
- With wireless mode on, the core calls the phone on its hands-free service,
  which makes its Android Auto connect, and the connection stays open for
  calls. NavBridge offers no headset service while bluez-alsa runs, so the
  phone knows the car only as a hands-free device. `Bluetooth ready for
  wireless Android Auto` logs `hands_free=true`. After the core restarts, or
  wireless mode is turned off and on, a phone whose hands-free connection is
  still open is not called again: turn the phone's Bluetooth off and on.
- When Android Auto asks whether the car knows the phone, in each session, the
  core opens the phone's hands-free connection if it is not open: a phone
  opens it itself on a pairing it has taken calls on before, but not always on
  a new one. The core logs `opened the phone's hands-free connection for
  calls`, or `could not open the phone's hands-free connection` with BlueZ's
  reason.
- On a Raspberry Pi's own Bluetooth chip, call audio is sent over its HCI link
  (a command run before bluez-alsa starts).
- Calls use CVSD (8 kHz), as most car kits do. The chip loses LC3-SWB's
  packets, and with mSBC, under wireless Android Auto, the phone at times
  chose it and never opened the call's audio link: the call stayed silent.
- Phones send a call's audio well below music's loudness, so the caller plays
  at the configured `call_volume_db` offset, from -12 to +18 dB,
  0 dB at first. Turned up, a word that would clip is turned down just
  enough, and comes back up over about half a second. The core logs `call
  volume` with each change, and the volume with each call (`volume_db`).
  CarPlay's calls play at the same volume, and log `CarPlay: the call plays
  at the call volume`.
- The phone cancels the echo itself. If the caller hears themselves, or the car
  is hard to hear, adjust `microphone` in settings.toml.
- Without bluez-alsa, calls stay on the phone, and the core logs `bluez-alsa
  cannot be asked about calls`.

## Diagnostics and validation

```bash
RUST_LOG=debug ./scripts/run_kms.sh
cargo test --workspace --features navbridge-core/rpi-ffmpeg,navbridge-ui/direct-kms
```

That test command is for the Pi. A PC's FFmpeg does not have the Raspberry Pi's
pixel formats, so there, use:

```bash
cargo test --workspace --features navbridge-ui/desktop
```

To render the PDC preview to `/tmp/navbridge-reverse-pdc.ppm`:

```bash
cargo test -p navbridge-ui --features navbridge-ui/direct-kms -- --ignored preview
```

Useful milestones: `Android accessory connected`, `Android Auto TLS authenticated`,
`projection video format established`, `PCM playback opened`. At debug level the
core also logs `projection video frames since the core started`, with the frames
decoded and dropped, every 5 seconds while the phone sends video.
The test suite includes real TLS exchanges, incremental USB framing and fragment
bounds, microphone permits, focus restoration and UI navigation/frame generations.
Real phone/display/audio confirmation remains necessary after protocol changes.

## Dependencies and attribution

NavBridge is built on Slint, FFmpeg, ALSA, libusb, OpenSSL (runtime `libssl3` on
Bookworm, `libssl3t64` on Trixie) and Rust protobuf 3.7.2, whose build-time code
generator is pure Rust: no `protoc` executable is needed. Wireless mode drives
the system's BlueZ through the pure-Rust zbus D-Bus library, and NetworkManager
through `nmcli`; no Qt libraries are needed. `Cargo.lock` pins the build
dependencies.

`install_systemd.sh` also installs what NavBridge uses while it runs: bluez-alsa
for calls (`bluez-alsa-utils` and `libasound2-plugin-bluez`), GPSD for the
position, chrony for the Pi's clock, and curl and dfu-util for updates.

Protocol references and reused identity material are documented in
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). NavBridge is GPL-3.0-or-later;
see [LICENSE](LICENSE).
