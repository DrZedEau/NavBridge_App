# NavBridge

NavBridge is a wired and wireless Android Auto head unit for Raspberry Pi 5 /
Compute Module 5, with a Rust backend and a separate Slint KMS interface. Connect an Android phone
directly with a USB data cable, unlock it, and accept Android Auto setup prompts.

Wireless Android Auto works over NavBridge's own 5 GHz hotspot once the phone
is paired over Bluetooth, and a paired phone's calls play on the car's speakers
and microphone over Bluetooth hands-free (see Calls). This build does not
provide iPhone CarPlay.
Music, navigation/assistant playback and assistant microphone capture use the
PCM2912A USB codec. An external GNSS receiver shows on the System page and, when
connected as the phone connects, gives Android Auto the car's position. The
last System page shows the car's speed, engine speed, temperatures, range and
consumption from its I-Bus, through the carrier board's microcontroller.

## Screenshots

The UI at 800x480, as a PC window draws it with frontend.toml's `scale = 2`;
the car's panel shows the same layout at 400x240. The data is sample data.

| Menu | Phone, pairing open |
| --- | --- |
| ![The menu: Phone, Settings and System tiles, the Bluetooth, Wi-Fi and GNSS lights and the time](docs/screenshots/menu.png) | ![The Phone page with pairing open and its time left](docs/screenshots/phone.png) |

| Settings | A phone asking to pair |
| --- | --- |
| ![Settings: the list of its pages, Application, Wireless, Audio, Video and IBUS Integration](docs/screenshots/settings.png) | ![The Bluetooth pairing code to compare, with Pair and Refuse](docs/screenshots/pairing.png) |

| System: Compute Module and USB devices | System: video and audio |
| --- | --- |
| ![CPU, RAM and temperature, and the four USB devices](docs/screenshots/system-module.png) | ![The UI and projection resolutions, the decoder, and the audio formats](docs/screenshots/system-video.png) |

| System: GNSS | System: the car, from its I-Bus |
| --- | --- |
| ![The GNSS receiver, fix, satellites, position, altitude, speed, HDOP and time](docs/screenshots/system-gnss.png) | ![Speed, engine speed, coolant and outside temperatures, range and consumption](docs/screenshots/system-ibus.png) |

| Reverse: the PDC |
| --- |
| ![The car from above, front to the left, with its four front and four rear sensor fields, and bands where they see something](docs/screenshots/reverse-pdc.png) |

## A 4:3 panel

NavBridge also runs on a 4:3 panel of 320x240. Choose it with Aspect ratio, on
Settings' Application page: it switches at once between 4:3 and 16:9, the name Settings
gives the 400x240 layout (which is really 5:3), and the choice survives a
restart. The panel's timing stays in the Pi's `/boot/firmware/config.txt`, which
NavBridge never changes.

Until Settings has chosen one, the UI starts in frontend.toml's shape, so that a
4:3 panel shows the whole layout from its first start:

```toml
width = 320
```

At 4:3, every screen is laid out 320 wide. Android Auto is asked for margins of
160 columns, 80 on each side of its 800x480 picture, so that the phone draws in
the 640x480 between them, and circles stay round; the core publishes only that
part, averaged 2:1 like the 5:3 panel's. A phone in a session when the shape
changes starts that session again, to get the margins. On the 400x240 panel, 4:3
draws the layout on the left, with black on the right.

## Architecture

- `navbridge-core`: Android Open Accessory USB discovery, GAL version exchange,
  TLS 1.2 peer verification, protobuf channel negotiation, keyboard input, night
  sensor, audio/video focus, H.264 and H.265 decoding, ALSA audio, GPSD, the I-Bus and
  system metrics.
- `navbridge-ui`: Slint menu (amber, blue or green) with status lights and a clock, Settings,
  four System pages, keyboard and touch navigation and the projection view. Escape/Home returns to the menu and gives video focus
  back to the car, so the phone pauses its video; returning to Phone
  restores it while retaining the phone session and audio.
- Bounded JSON-lines IPC carries commands and snapshots through a Unix socket.
  Video uses a generation-aware frame file beside the socket
  (`/run/navbridge/video.rgba`, open only to the services' group) rather than
  JSON. See [architecture](docs/ARCHITECTURE.md).
- Projection is H.264, or H.265 when chosen in Settings, at 800x480, averaged
  2:1 (area scaling, with full chroma) to the 400x240 panel. Every picture is decoded, but of those that queue up while decoding
  lags, only the newest is scaled and shown.
  FFmpeg normalizes full/limited color range. The phone is asked for 60 fps;
  the DPI is configurable.
  The Pi 4 / CM4's hardware H.264 decoder (`h264_v4l2m2m`) is used when
  present; the Pi 5 / CM5 has none and decodes H.264 in software. H.265
  decodes on the HEVC hardware of the Pi 4 and 5 and their CMs
  (`rpi-hevc-dec`, through Raspberry Pi FFmpeg's DRM hwaccel), else in
  software. On a CM5, decoding, scaling and publishing 800x480 at 60 fps
  takes about 14% of one core with H.265 in hardware, against about 25% for
  H.264 and 34% for H.265 in software.
- A dedicated USB reader uses 16 KB transfers and a bounded queue. The session
  worker handles replies without interrupting reads. USB unplug/error clears
  decoder, playback and capture state; a new connection negotiates fresh TLS
  and media sessions. The ADB interface is excluded.
- Stopping the core (SIGTERM or SIGINT) first asks the phone to end its
  session; a second signal exits at once. A phone left in accessory mode by an
  earlier run is reset at startup, so its first session starts cleanly.

## Build and run

Use native 64-bit Raspberry Pi OS Lite (Bookworm or Trixie):

```bash
cd ~/NavBridge_App
./scripts/install_build_deps.sh
./scripts/build_kms.sh
./scripts/run_kms.sh
```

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
UI out for a 4:3 panel, and `--640x480` draws that twice as large. A phone plugged into
the PC starts Android Auto as on the Pi. Settings
cannot be kept there, as `/var/lib/navbridge` belongs to root: changes last
until the core stops, with a warning in its log. Wireless mode switches `wlan0`
(core.toml's `[wireless] interface`), which most PCs do not have. `run_kms.sh` refuses to start inside the desktop,
which owns the display, and `install_systemd.sh` refuses to take tty1 from a
display manager unless given `--force`, for a dedicated kiosk PC.

| Script | Purpose |
| --- | --- |
| `install_build_deps.sh` | Rust, native build/runtime packages and udev rules. |
| `build_kms.sh` | Build binaries and a complete release archive. |
| `run_kms.sh` | Run the local build on the display (KMS); clean up both processes together. `--detach` runs it in the background. |
| `run_desktop.sh` | Run the local build in a window on a desktop PC. |
| `install_systemd.sh` | Deploy existing binaries, runtime packages, udev rules and two services. Never builds. |
| `install_runtime_deps.sh` | Runtime packages, GPSD and udev rules only; on a Pi, also the clock from GNSS (chrony). |
| `install_splash.sh` | The boot splash on the panel. `--uninstall` removes it. |

See [installation guide](docs/installation-lite.md) for releases and systemd.

## Configuration

`config/core.toml`:

```toml
socket_path = "/run/navbridge/core.sock"
snapshot_interval_ms = 500

[projection]
dpi = 160
codec = "h264"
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
capture_device = "plughw:CARD=CODEC,DEV=0"
```

`[wireless]` names the Wi-Fi interface that becomes the hotspot for wireless
Android Auto, and its 5 GHz channel: 36, 40, 44 and 48 need no radar detection,
and which others an access point may use depends on the country. A hotspot
created earlier moves to a changed interface or channel at its next start,
keeping its name and password; the core logs `the hotspot follows core.toml`.

`[projection]` sets the phone's picture, for Android Auto now and CarPlay once
the core starts it: `dpi`, `codec`, `decoder`, and `left_hand_drive`, which
side the driver sits. A core.toml from before has them in `[android_auto]`,
where they are still read, and the core logs that they now go in
`[projection]`; a key set in both takes `[projection]`'s.

`codec` is the video codec the phone is asked for: `"h264"`, which every phone
encodes, or `"h265"`. A phone without H.265 stays on H.264, and video decodes
either way; the core logs the codec the phone chose (`Android Auto video
codec`). Settings' choice replaces core.toml's.

`decoder = "auto"` tries the board's hardware decoder for the codec first: for
H.264 the Pi 4 / CM4's, for H.265 the HEVC one of the Pi 4 and 5. It falls back
to FFmpeg's software decoder when there is none, as for H.264 on the Pi 5 /
CM5; it also falls back for the rest of the run if the hardware decoder fails
or returns no frame for 30 pictures, then asks the phone for a keyframe. `decoder =
"software"` never tries the hardware one. The core logs the decoder it uses, and
System's Video box shows it.

The core always asks the phone for 60 fps; an `fps` line left in an older
core.toml is ignored. The frame-rate wire value for 60 fps is 1 (30 fps is 2),
verified on the Pixel/CM5 during live comparison. Older AASDK definitions
reverse these values. The frontend loads each frame as soon as the core
publishes it (inotify on `/run/navbridge`) and shows it at the panel's next refresh.
Measured animation rates can be below the requested maximum, especially when
the phone reduces updates for static screens. For a frontend update-rate log
every 5 seconds, start with `NAVBRIDGE_FRAME_STATS=1 ./scripts/run_kms.sh`.

Restart after changing projection settings in core.toml. DPI changes logical
UI density, not the video or physical display resolution; Settings switches it
between 160 and 140, and the codec between H.264 and H.265, and those choices
replace core.toml's. Audio defaults use the stable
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
against the Google Automotive Link CA. Unknown settings are rejected, so a
misspelled key stops the core with an error instead of being silently ignored;
frontend.toml's stop the UI in the same way.

Android USB rules cover AOA, any device that shows a file-transfer (MTP or PTP)
or ADB interface, whoever made it, and common phone vendors. For a phone that
shows neither and whose vendor is absent from
`packaging/70-navbridge-android.rules`, add an equivalent vendor rule, reload
udev and replug the phone. A phone-like device that cannot be opened or does not
support AOA is skipped until it is replugged, so it cannot hide a phone on
another port. Audio, Arduino and GNSS interfaces are not probed as phone
accessories.

## Keyboard

Bindings live in `config/keyboard.toml`. The keyboard acts at all times, as on
a PC; in the car, the car's buttons act alongside it (see The car's buttons).

| Key | Action |
| --- | --- |
| Arrows, W/D | Navigation (W = up, D = right) |
| Enter/Space | Select |
| Backspace | Android Auto back; back in NavBridge pages |
| Escape/Home | NavBridge menu without disconnecting |
| N / B | Next / previous track |
| V | Android Auto voice assistant |
| A / E | Answer / end or reject a call (phone-dependent; the call's audio plays in the car, see Calls) |
| H | Android Auto home |
| M / S | Open the navigation app / media in Android Auto |
| P | Pause or resume music (the phone knows which) |
| Page Up / Page Down | Day / night mode from any page, until the low beam next goes on or off |
| Ctrl / Alt | Parking brake on / off from any page: Android Auto's driving restrictions off / on |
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
handbrake, the car counts as moving, as the phone otherwise assumes. The state survives phone
reconnects like night mode. The board should tap the key (press and release)
when the brake changes, and once more when it powers up, rather than hold it:
held, Ctrl and Alt together with Backspace would quit the UI. The phone can
still restrict itself when it notices it is moving. Without a phone, the projection page
shows the connection status while the core keeps looking for one.

## Touch and mouse

A touchscreen panel (through libinput on the Pi) or the left mouse button in a
PC window works alongside the keyboard:

- **Menu**: a tap opens a tile.
- **Page titles** (‹ Phone, ‹ Settings, ‹ System): a tap returns to the menu.
- **Phone**: a tap switches Enable pairing. Android Auto's screen takes one
  finger's taps and drags, as the core declares an 800x480 touchscreen to the
  phone (640x480, the part it draws in, on a 4:3 panel); Exit in Android Auto's
  launcher returns to the menu.
- **Settings**: a tap on a line of the list opens its page, and a tap on the
  page's title (‹ Wireless, say) goes back to the list. On a page, a tap
  switches Hotspot, Default phone, Theme, Aspect ratio, Automatic switch, Reverse, DPI
  and Codec, shows or hides Password, and Disconnect or Connect and Set car
  clock act at once. A tap
  opens a level (Speakers, Calls, Microphone); then a tap on
  the left or right half of its value steps it (by 1%, or 1 dB for Calls),
  repeating while held, and a tap on its label closes it.
- **System**: a swipe turns the page its way; a tap turns it towards its side.
- **Bluetooth pairing**: PAIR and REFUSE buttons, as well as Enter and Back.

## Menu

The menu shows NavBridge and the core's status light at the top, three tiles in
the middle and, at the bottom, the BT, WIFI and GNSS lights and the time.
Left/Up and Right/Down move between the tiles, Enter opens one, Back or Escape
returns:

- **Phone**: the connected phone's screen, Android Auto in this build (CarPlay
  is not in it yet). While there is none: the Enable pairing switch at the top,
  dimmed while the hotspot is off, and in the middle "Waiting for phone" with
  the hotspot off, "Waiting for paired phone" with it on (or the default
  phone's name), "Disconnected" once Settings disconnected the phone, or while
  pairing is open, the name to pair with and the time left.
- **Settings**: a list of pages: the UI's theme and aspect ratio; the hotspot
  for wireless Android Auto, its password, the phone it connects and the end
  of its session;
  the audio codec's speaker volume and microphone gain, and the call volume;
  the phone's DPI and video codec; and whether the screen switches to
  NavBridge when it starts, what it shows in reverse, and the car's clock (see
  below).
- **System**: the System pages.

Lights are green when on and red when off. CORE: the UI is connected to the
core. BT: Bluetooth is ready for wireless phones. WIFI: the hotspot is up.
GNSS: the receiver has a fix; orange while a receiver is connected without one.
The time is the Pi's local time, shown only while its clock is synchronized,
by GNSS or the network (see GNSS), as `timedatectl` reports it; until then
the corner stays blank, as the time may be wrong. The tiles' icons are in
`crates/ui/ui/icons`.

## Settings

Settings opens on a list of five pages: Application, Wireless, Audio, Video
and IBUS Integration. Left/Right (or Up/Down) choose one and Enter opens it;
Back returns to the menu.

A page shows its rows, the width of the screen, under its name. Left/Right
(or Up/Down) choose a row. Enter flips
a switch, Hotspot or Automatic switch, shows or hides the password,
disconnects or connects the phone, and sets the car's clock, at once; on the
other rows, it opens the row: it is outlined
and its value takes arrows. Left/Right then change the value, which takes effect
at once, and Enter or Back close the row again. Back on a closed row returns
to the list, on the page it came from; Escape returns to the menu from
anywhere.

| Page | Row | Values | Notes |
| --- | --- | --- | --- |
| Application | Theme | Amber / Blue / Green | The UI's colours, on black; at once |
| | Aspect ratio | 16:9 / 4:3 | The UI's shape, 400x240 or 320x240, at once; a phone in a session starts it again (see [A 4:3 panel](#a-43-panel)) |
| Wireless | Hotspot | Switch, on / off | Wireless Android Auto (see below) |
| | Password | Hidden / the hotspot's password | For a computer to join the hotspot (see below), in a monospace font; n/a until the hotspot has started since the core did, and hidden again when the core restarts |
| | Default phone | Any / each paired phone | The only phone NavBridge calls; Any calls them all |
| | Disconnect | The phone in a wireless session, else n/a | Ends its session; the row then reads Connect, which calls the phones again |
| Audio | Speakers | 0-100%, 1% steps | The codec's `Speaker` level; held keys repeat |
| | Calls | -12 to +18 dB, 1 dB steps | How much louder than Speakers calls play, 0 dB at first; held keys repeat |
| | Microphone | 0-100%, 1% steps | The codec's `Mic` capture gain; held keys repeat |
| Video | DPI | 160 / 140 | The phone gets it when it next connects |
| | Codec | H.264 / H.265 | The phone is asked for it when it next connects |
| IBUS Integration | Automatic switch | Switch, off / on; off at first | On, the core asks the board for NavBridge's picture when it starts (see [The car's buttons](#the-cars-buttons)); off, the screen stays on the factory navigation until the telephone button. It applies at the next start |
| | Reverse | None / Camera / PDC; None at first | What the screen shows in reverse: nothing, the reverse camera, or the PDC's car and sensors (see [Reverse](#reverse)); at once |
| | Car | Default / E85 / E86 / E46 / E38 / E39 / E83; Default at first | The car the PDC's page draws: the model's own drawing, or Default's for any other (see [Reverse](#reverse)); at once |
| | Set car clock | The time it gives, Sent, Not synced or n/a | Gives the car's clock the Pi's local time, through the board (see [The car's buttons](#the-cars-buttons)); only with the board connected (else n/a) and the Pi's clock synchronized, by GNSS or the network (else Not synced) |

The DPI and the codec apply when a phone next connects. A phone that cannot
encode H.265 stays on H.264; System's Video box shows the decoder that runs
(`h264` or `hevc`, hardware or software). The audio codec has fewer steps than 1%
(`Speaker` 0-76, `Mic` 0-42), so a press does not always change what is heard.
The Calls level applies at once, during a call too (see Calls); it shows n/a while
calls do not play in the car (`[audio] enabled = false`).
Choices are kept in
`/var/lib/navbridge/settings.toml`, a level half a second after its last step,
so that a held key writes once; the levels are set again whenever the codec
appears, as a power cut can lose ALSA's own copy.

## System pages

1. Compute Module (CM5 or CM4): CPU/RAM usage and temperature. USB Devices:
   four rows, USB 1 to 4, each a plugged-in device named as lsusb names it (the
   maker, then the product, each from udev's hardware database, else as the
   device gives it), in the order of their ports, hubs left out; Empty for the
   rest.
2. Video: UI resolution, projection resolution (Android Auto; CarPlay is not in
   this build) and the video decoder in use: FFmpeg's version, the decoder's
   name, and software or hardware. Audio: the codec's output and input, stereo
   or mono, and their sampling rates as the hardware runs them; Idle while
   nothing plays or records.
3. GNSS: GPSD receiver/port, connection/fix status, satellite counts, coordinates,
   MSL altitude, speed, HDOP and UTC fix time.
4. IBUS: the car's readings (see below).

Left/Up and Right/Down change System pages; four lights at the top centre show
which is open. GNSS readings expire after five
seconds. GPSD handles supported USB receivers and hotplug; unsupported adapters
need a stable `/dev/serial/by-id/` entry in `/etc/default/gpsd`. Do not select the
Arduino.

If GPSD reports a receiver when the phone connects, Android Auto is offered the
car's location and gets every fix (usually once a second): position, accuracy,
altitude, speed, and heading while moving. Its speed sensor gets each fix's
speed too, the I-Bus's standing in without one (see I-Bus). The core logs
`Android Auto uses the car's GNSS position` when the phone takes it. Without a receiver at connection,
the phone uses its own GPS; a receiver plugged in later counts from the next
connection.

The receiver also sets the Pi's clock, which the OS manages, not NavBridge:
on a Raspberry Pi, `install_runtime_deps.sh` replaces systemd-timesyncd with
chrony, which takes GPSD's time (`/etc/chrony/conf.d/navbridge-gnss.conf`)
as well as network time when there is any, and runs GPSD from boot
(`GPSD_OPTIONS="-n"`). A Pi that starts with the wrong time jumps to the right
one at the receiver's first fix; a USB receiver's time is good to about a tenth
of a second. chrony also keeps the RTC set, where there is one, as on a CM5
with its battery. `chronyc sources` lists `GPS`, marked `*` while it sets the
clock. The time also matters to Android Auto, whose phone certificate is
checked against it.

## IBUS (System page 4)

The carrier board's microcontroller (the NavBridge CM4's STM32C071) hears the
car's I-Bus (BMW E46 and E85 electrics) and passes each frame to the Pi over
USB serial, one line each, such as `IBUS1 RX 7323494 8004BF110329`: bus,
direction, its milliseconds since it started, and the frame in hex. The core
reads `[ibus] device` in core.toml, the board's stable `/dev/serial/by-id/`
name (`usb-NavBridge_NavBridge_CM4_MCU-if00` by default), checks each frame's
length and checksum, and reopens the port whenever the board is unplugged and
back. It only reads the port: it sends nothing to the board, nor towards the
car.

From the instrument cluster's broadcasts, System page 4 shows:

| Tile | I-Bus message | Notes |
| --- | --- | --- |
| Speed | `18`, road speed | In steps of 2 km/h; the GNSS speed beside it while there is a fix |
| Engine | `18`, engine speed | In steps of 100 rpm |
| Coolant, Outside | `19` | °C |
| Range | `24`, value `06` | km left, from the cluster's on-board computer |
| Consumption | `24`, value `04` | Its average consumption 1, L/100 km |

The on-board computer sends its values as the text it would show: all of them
as the ignition comes on, then from time to time. Range and consumption hold
until it sends them again, and show n/a while it shows dashes, or in miles or
mpg. The ignition (`11`) is not shown but still read: it clears the speeds and
starts the shutdown (see Shutdown).

A changed reading shows at once. How often one changes is up to the cluster:
it sends road and engine speed every 2 seconds, and NavBridge cannot ask for
them sooner, as it never sends on the bus.

Speed and engine speed go back to n/a after 10 seconds without an update, or
when the ignition is off; everything does after 10 seconds without any I-Bus
traffic, as the car is then asleep.

Android Auto gets the speed too: a phone connecting while the I-Bus is read, or
a GNSS receiver is connected, is offered a speed sensor. It gets the GNSS fixes'
speed, and the I-Bus's readings (each snapshot: twice a second, and at each
change) while no fix
under 2 seconds old gives one, as without a fix or a receiver. The core logs
`Android Auto uses the car's speed` when the phone takes it, then `Android
Auto's speed comes from GNSS fixes` or `from the I-Bus` at each change.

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
the screen shows then is Settings' Reverse (see [Reverse](#reverse)).

### Reverse

Settings' Reverse, on the IBUS Integration page, chooses what the screen shows
while the car is in reverse:

- **None** (at first): nothing; the screen stays as it is, and keys and taps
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
  (again whenever its port opens, as the firmware starts without) and
  `PDC OFF` otherwise, and logs `told the board whether to ask the PDC in
  reverse`. With `PDC ON`, the firmware is to ask the PDC itself while the
  car is in reverse, as BlueBus does (`3F 03 60 1B`, from the diagnosis
  address, four times a second), and stop at the end of reverse or when the
  port closes; the core only reads the answers. A firmware without the
  command answers `ERROR unknown command`, and the page shows the car alone.
  The PDC's answer (`A0`) holds rear left, rear right, rear centre
  left and right, front left, front right, front centre left and right, in
  that order, in cm up to 150 at a field's edge, 255 for nothing seen.
  Distances older than 2 seconds are dropped. The units and the order are
  BlueBus's; they have not been checked in a car yet.

  Settings' Car chooses the drawing. The E86 (Z4 Coupé), E46 (3 Series),
  E38 (7 Series), E39 (5 Series) and E83 (X3) each have their own, built
  into the UI from `crates/ui/ui/cars/e86.svg` and so on; the E85 (Z4
  Roadster) shows the E86's until it has its own. Default, for any other
  car, is the E46's (`crates/ui/ui/cars/default.svg`), or the SVG that
  `pdc_car` in frontend.toml names. Every drawing is seen from above, front
  to the left, as lines on a transparent background, 512 by 248 for the
  car to fill its place; the page draws every line in the theme's colour.
  A drawing made front up, 248 by 512, goes in turned a quarter to the left
  inside the SVG (`<g transform="translate(0 248) rotate(-90)">` around
  it), as the built-in ones are.

With Camera or PDC, the reverse page covers every screen and takes no keys or
taps except day/night and the parking brake; it goes when the gearbox leaves
reverse.

The light module (`D0`) reports the lamps (`5B`, the first data byte's `0x02`
bit is the low beam) at each change and every 30 seconds while they are on,
and night mode follows the low beam (see Keyboard); the core logs `night mode
follows the headlights` with each change. The line below the readings shows
the link and how many frames it carried; damaged frames point to a wiring or
interference problem.
With `RUST_LOG=debug`, the core logs each reading that changes and, once each,
the kinds of message it does not decode, to find out what else the car sends.
The systemd service reads the port through the `dialout` group.

### The car's buttons

While the core reads the I-Bus, NavBridge acts on the car's buttons itself:
the radio panel's presets, arrows, MENU, CLOCK and tape direction keys, its
knob, and the steering wheel's buttons. The core reads them from the I-Bus
frames, and the UI acts on each as on the key of the same action.
`[ibus.buttons]` in core.toml says what each button does, with the action
names of keyboard.toml. The shipped table:

| Button | Press frame | Command | In Android Auto |
| --- | --- | --- | --- |
| Preset 1 | `F0 .. .. 48 11` | `voice_assistant` | The assistant |
| Preset 2 | `F0 .. .. 48 01` | `back` | Back (NavBridge: back to the menu, or from a Settings page to its list) |
| Preset 3 | `F0 .. .. 48 12` | `open_maps` | The navigation app |
| Preset 4 | `F0 .. .. 48 02` | `open_media` | The media screen |
| Preset 5, 6 | `F0 .. .. 48 13`, `03` | `up`, `down` | Another region (NavBridge: previous, next) |
| >, < | `F0 .. .. 48 00`, `10` | `next_track`, `previous_track` | Next, previous track |
| MENU | `F0 .. .. 48 34` | `phone_home` | Its home screen |
| CLOCK | `F0 .. .. 48 07` | `home` | – (NavBridge's menu, the phone still connected) |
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
  the board: their presses always come under `RGB NAV`, so they have no name
  in `[ibus.buttons]` and cannot be bound.
- Nine commands send the phone further keys: `phone_menu`, `phone_music`,
  `phone_contacts`, `phone_calendar`, `phone_settings`, `phone_notification`,
  `phone_app_switch`, `phone_radio` and `phone_tel`. What the phone does with
  each is not documented, and may be nothing.
- `phone_key_<code>` sends any key by its Android or Android Auto code, such
  as `phone_key_2` (SOFT_RIGHT) or `phone_key_65544` (TURN_CARD), and the car
  then also tells the phone it has that key, for trying the keys that have no
  name here. It is for `[ibus.buttons]` alone, not keyboard.toml.

The buttons act only while the screen shows NavBridge's picture. The board
switches the picture itself, and says which one shows with a line of its own:
`RGB RPI` for NavBridge's, `RGB NAV` for the factory navigation's, as soon as
the core opens the port, then at each change. Under `RGB NAV`, and until the
board has said which picture shows, the core drops every button press: they
are for the navigation and the radio. The board announces a switch to the
navigation before the press that caused it, and a switch to NavBridge after
it, so the buttons that switch the picture never act on NavBridge. Readings
count whatever the picture: the ignition off (`80 04 BF 11 00`) still shuts
the Pi down (see Shutdown). The core logs `the display's picture` at each
change.

The board starts on the navigation's picture. With Settings' Automatic switch
on, the core sends it `RGB RPI` the first time it opens the port after it
starts, and logs `asked the board for NavBridge's picture`; the board replies
with its `RGB RPI` line. A port that comes back later, as when the board is
unplugged, gets nothing, and with the switch off the core sends the board
nothing at start. Its firmware types no keys, so a USB keyboard acts alongside
the car's buttons without any of them acting twice.

Settings' Set car clock sends the board the Pi's local date and time, 24-hour,
as it is when the line goes, within half a second of the press:
`TIME 2026-11-26 19:45:30`. The board's firmware puts it on the car's I-Bus for
the car's clock; the seconds let it wait for the next minute, as the car's
clock takes hours and minutes. The core logs `asked the board to set the car's
clock` with the line, and `the board replied` with any `TIME ...` or
`ERROR ...` line that comes back (a firmware without the command answers
`ERROR unknown command`). It sends nothing unless the board is connected and
the Pi's clock is synchronized (see GNSS), so that a Pi that started with the
wrong time does not pass it on to the car.

With `RUST_LOG=debug`, the core logs `I-Bus button` with each one it decodes,
pressed, held or released, to check the codes in the car, and `I-Bus button
dropped` for those that come under `RGB NAV`.

### Shutdown

When the cluster reports the ignition off, the core shuts the Pi down at
once through systemd-logind, which the installer's polkit rule
(`51-navbridge-power.rules`) lets the service's account do; position 1 (radio)
counts as on. The core logs `ignition off`, then `shutting the Pi down: the
ignition is off`. With `shutdown_delay_s` above 0, it waits that many seconds
first, and turning the key back meanwhile, as for an engine restart, cancels
it.
`shutdown = false` in core.toml's `[ibus]` keeps the Pi on, and
`run_desktop.sh` always sets it, so the car never shuts a PC down. The current
board also presses the Pi's power button and cuts its power 3 seconds after
the ignition goes off; the next board leaves the shutdown to NavBridge and keeps
the Pi powered until it is off.

## Wireless Android Auto

The phone needs Android 11 or later with 5 GHz Wi-Fi; on some phones
"Wireless Android Auto" must also be enabled in the Android Auto settings. On
NavBridge:

- **Hotspot**, the switch on Settings' Wireless page. On: the built-in Wi-Fi becomes the hotspot
  `NavBridge-XXXX` (5 GHz, channel 36 unless core.toml's `[wireless]` names
  another, WPA2, address 10.42.0.1) and Bluetooth
  takes the same name. NetworkManager's profile `navbridge-hotspot` is created on
  first use with a random password, which Settings' Password shows, as does
  `sudo nmcli -s -g 802-11-wireless-security.psk connection show navbridge-hotspot`.
  Off, and whenever NavBridge stops: NetworkManager reconnects the saved
  home network; the hotspot never starts on its own, so a reboot also returns to
  it.
- **Enable pairing**, the switch at the top of the Phone page while no phone
  is connected and the hotspot is on: Enter switches pairing on or off. For 2 minutes, phones can find
  NavBridge. Pair from the phone's Bluetooth settings; NavBridge then shows the
  6-digit code. Enter pairs if the phone shows the same code; Back refuses.
  The switch goes off by itself once the 2 minutes are up or a phone has
  paired.

A paired phone gets the hotspot's details over Bluetooth, joins it and starts
Android Auto over Wi-Fi. While wireless mode is on and no phone is connected,
NavBridge calls paired phones every 20 seconds, except while pairing is open,
so Android Auto starts once the
phone is in range with Bluetooth and Wi-Fi on. With several paired phones, the
calls stop at the first whose Android Auto connects. A phone plugged in by USB still
comes first.

Settings' Default phone narrows the calls to one paired phone, kept in
`settings.toml` (`default_phone`, its Bluetooth address); Any calls them all.
Another paired phone still connects if it starts Android Auto itself.
Disconnect asks the phone in a wireless session to end it. NavBridge then calls
no phone and turns that one away, until Connect in the same row, wireless mode
switched off and on, or a restart of the core. The core logs `default phone for
wireless Android Auto`, `wireless Android Auto paused`, and for a phone turned
away, `the phone's Android Auto turned away`.

The choice is kept in `/var/lib/navbridge/settings.toml`, so the next start
brings the hotspot back. At boot, the core's service waits for NetworkManager
and BlueZ. A hotspot that does not start, as when the Wi-Fi is ready a moment
after NetworkManager, is tried again 2 seconds later, then after twice as long
each time, up to 5 minutes. To start with wireless mode on whatever was saved,
pass `--wireless` to `navbridge-core` or `./scripts/run_kms.sh`. The UI can
still turn it off; that choice is saved for starts without the flag. While
wireless mode is on, the Pi is off the home network and SSH drops. A computer
can join the hotspot instead, with the password Settings' Password shows, and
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
Android Auto` (with its RFCOMM channel), `Bluetooth pairing request`,
`Bluetooth phone paired`, `called the phone over Bluetooth`, `the phone's
Android Auto connected over Bluetooth`, `the phone has the hotspot's details`,
`wireless Android Auto phone connected`. Otherwise the warning `wireless Android
Auto setup failed` gives the reason, such as a phone that could not join the
hotspot. The call logs how long the phone took to answer (`ms`), and the
handshake how long it waited for the hotspot (`waited_ms`).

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
  settings). Pairing a new phone still needs wireless mode on.
- When Android Auto asks whether the car knows the phone, in each session, the
  core opens the phone's hands-free connection if it is not open: a phone
  opens it itself on a pairing it has taken calls on before, but not always on
  a new one. The core logs `opened the phone's hands-free connection for
  calls`, or `could not open the phone's hands-free connection` with BlueZ's
  reason.
- On a Raspberry Pi's own Bluetooth chip, call audio is sent over its HCI link
  (a command run before bluez-alsa starts) and LC3-SWB is turned off: the chip
  loses its packets, so phones use mSBC (16 kHz).
- Phones send a call's audio well below music's loudness, so the caller plays
  at Settings' Calls level: how much louder than Speakers, from -12 to +18 dB,
  0 dB at first. Turned up, a word that would clip is turned down just
  enough, and comes back up over about half a second. The core logs `call
  volume` with each change, and the volume with each call (`volume_db`).
- The phone cancels the echo itself. If the caller hears themselves, or the car
  is hard to hear, raise or lower Microphone in Settings.
- Without bluez-alsa, calls stay on the phone, and the core logs `bluez-alsa
  cannot be asked about calls`.

## Diagnostics and validation

```bash
RUST_LOG=debug ./scripts/run_kms.sh
cargo test --workspace --features navbridge-core/rpi-ffmpeg,navbridge-ui/direct-kms
```

To see the screens without the panel, the UI renders them with sample data into
`/tmp/navbridge-*.ppm`:

```bash
cargo test -p navbridge-ui --features navbridge-ui/direct-kms -- --ignored preview
```

The `*-800x480.ppm` renders, converted to PNG, are the screenshots in
`docs/screenshots`. The `*-320x240.ppm` renders show a 4:3 panel.

Useful milestones: `Android accessory connected`, `Android Auto TLS authenticated`,
`projection video format established`, `PCM playback opened`. At debug level the
core also logs `projection video frames since the core started`, with the frames
decoded and dropped, every 5 seconds while the phone sends video.
The test suite includes real TLS exchanges, incremental USB framing and fragment
bounds, microphone permits, focus restoration and UI navigation/frame generations.
Real phone/display/audio confirmation remains necessary after protocol changes.

## Dependencies and attribution

The direct backend adds OpenSSL (runtime `libssl3` on Bookworm, `libssl3t64` on
Trixie), Rust protobuf 3.7.2 and its build-time pure-Rust code generator.
Wireless mode drives the system's BlueZ through the pure-Rust zbus D-Bus
library, and NetworkManager through `nmcli`; no Qt or Bluetooth libraries are
needed.
Existing FFmpeg, ALSA, libusb and Slint dependencies remain necessary.
No `protoc` executable is needed. `Cargo.lock` pins the build dependencies.

Protocol references and reused identity material are documented in
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). NavBridge is GPL-3.0-or-later;
see [LICENSE](LICENSE).
