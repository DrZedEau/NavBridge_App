# Using NavBridge in the car

How to use NavBridge from the driver's seat, with the
[NavBridge CM4](https://github.com/DrZedEau/NavBridge_CM4) board: switching
the screen, the CD changer menu, connecting a phone, and the car's buttons. To
install NavBridge, see [the installation guide](installation-lite.md). The
[README](../README.md) has the details behind each feature.

## The screen

When the ignition comes on, the board starts the Pi. The factory navigation
stays on the screen while the Pi boots. Once NavBridge runs, the board
switches the screen to NavBridge's picture (Settings, **Autoswitch**).

- The **Telephone** button switches between the factory navigation and
  NavBridge's picture.
- **AM**, **FM**, **MODE**, **RADIO**, **TONE**, **SELECT** and **INFO** bring
  the factory navigation back.
- NavBridge's picture shows the phone's screen once a phone is connected. Until
  then it shows the NavBridge logo, with the phone's state under it: `Waiting
  for a phone`, `Connecting to <phone>`, or the error that stops it.
- The car's buttons act on the phone only while NavBridge's picture is on the
  screen. Under the factory navigation, they work as they always have.

When the ignition goes off, the Pi shuts down at once. Settings and paired
phones are kept for the next drive.

## The CD changer menu

The board shows NavBridge's menu on the factory screen, through the radio's CD
changer mode. The radio then plays NavBridge's sound.

1. Press **MODE** until the radio plays the CD changer. **NavBridge** shows in
   the track title.
2. Turn the knob to highlight a row, and press it to choose.
3. **Back**, at the bottom left of each page under it, goes back one level.

The top-right corner shows NavBridge's state. **Ready** means NavBridge is
running. **Wait** means the Pi is on and NavBridge is starting. **Off** means
the Pi is off. You can browse the menu while the Pi boots, but values show
`--` until NavBridge answers.

| Entry | What it has |
| --- | --- |
| NavBridge | **AA - CarPlay**, **Wireless**, **Pair phone** and **Paired phones** |
| Settings | The reverse screen, the car's drawing, the switch to NavBridge at start, the GPS receiver's rate |
| Audio | Speaker, microphone and call levels |
| Video | The phone's picture: UI size, codec and the display's shape |
| GNSS | The GPS receiver: fix, satellites, position |
| System | The Pi: model, CPU, temperature, memory |

### NavBridge

| Left | Right |
| --- | --- |
| **AA - CarPlay**: switches the screen to NavBridge, with the phone's screen in front | **Pair phone**: lets a new phone pair, for 2 minutes |
| **Wireless**: wireless Android Auto and CarPlay, and the hotspot's password | **Paired phones**: up to four paired phones |

## Connect a phone for the first time

### Android phone (Android Auto)

The phone needs Android 11 or later, with 5 GHz Wi-Fi. On some phones,
**Wireless Android Auto** must also be turned on in the Android Auto settings.

1. In the CD changer menu, open **NavBridge**, then **Wireless**, and press
   **Enable** so that it shows **On**. NavBridge starts its Wi-Fi hotspot,
   named `NavBridge-XXXX`.
2. Go **Back**, and press **Pair phone**. The row counts down the seconds
   left, from 120.
3. On the phone, open the Bluetooth settings, choose `NavBridge-XXXX` and
   confirm. If the phone shows a code, accept it: the car's screen cannot show
   one to compare. Allow phone calls if the phone asks.
4. The phone gets the hotspot's details over Bluetooth, joins it and starts
   Android Auto. The first time, follow the phone's own Android Auto prompts.
5. Press **AA - CarPlay** to see it, or the **Telephone** button.

Pairing closes once the phone has paired, or after the 2 minutes. Pressing
**Pair phone** again closes it sooner. While it counts down, any phone in range
can pair, so open it only when you need it.

### iPhone (CarPlay)

CarPlay is on as shipped: `enabled = true` under `[carplay]` in
`/opt/navbridge/config/core.toml`. Set it to `false` and run `sudo systemctl
restart navbridge-core` to turn it off; an installation from before keeps its
own core.toml, where it may still be off. Pair the iPhone as above:
**Wireless** **On** if it is off, then **Pair phone**, then `NavBridge-XXXX`
in the iPhone's Bluetooth settings. If the iPhone asks whether to use CarPlay, accept.
It then joins the hotspot and shows CarPlay.

> [!NOTE]
> Some features might not work with CarPlay.

## Every day

While wireless mode is on and no phone is connected, NavBridge calls the paired
phones every 20 seconds. Get in with the phone's Bluetooth and Wi-Fi on, and
Android Auto or CarPlay starts by itself. With several paired phones, the first
one to connect is used. If CarPlay's screen drops while the iPhone stays
connected over Bluetooth, the iPhone asks again and CarPlay comes back by
itself.

One phone at a time has the screen and the sound: the last one to connect.
An iPhone whose CarPlay starts while Android Auto runs takes over, and the
Android phone waits until CarPlay ends. An Android phone that connects while
CarPlay runs takes over, and the iPhone waits until Android Auto ends; it
then comes back by itself. To switch to the iPhone that waits sooner, turn its
Bluetooth off and on again. A phone whose screen starts again, as a new
**Display** shape asks, keeps its turn.

Wireless mode stays on from one drive to the next until you turn it off. While
it is on, the Pi uses its Wi-Fi for the hotspot, so it is off your home
network.

## Paired phones

**Paired phones** lists up to four paired phones by name, in alphabetical
order. Press one to open its page:

- **Disconnect** ends its Bluetooth connections, calls included, and its
  wireless Android Auto or CarPlay. The phone stays paired. NavBridge stops
  calling it, and an iPhone's CarPlay stays off, until wireless mode is next
  turned on, so another phone can connect.
- **Forget** removes the Bluetooth pairing and any CarPlay keys linked to
  that phone. If you paired an iPhone with an older version of NavBridge,
  connect it to CarPlay once after updating so NavBridge can identify its
  saved key before you use **Forget**. To pair it again later, also remove
  `NavBridge-XXXX` from the phone's Bluetooth list first, then use **Pair phone**.

## Wireless

- **Enable** turns wireless mode on or off at once, and it stays that way
  across drives.
- **Password** is the hotspot's. It shows `****` until you press it. Press it
  again, or leave the page, to hide it. It shows `--` until wireless mode has
  been on once. Phones get it over Bluetooth, so you need it only to join the
  hotspot from a computer (see
  [Wireless Android Auto](../README.md#wireless-android-auto)).

## The car's buttons with a phone

With the phone's screen showing, the car's buttons control it:

| Button | Android Auto and CarPlay |
| --- | --- |
| Knob, turn | The previous or next item |
| Knob, press | Choose |
| Preset 1 | Voice assistant (Siri on an iPhone) |
| Preset 2 | Back |
| Preset 3 | Navigation app |
| Preset 4 | Media |
| Preset 5, 6 | Move up or down between parts of the screen |
| **>**, **<** | Next, previous track |
| Tape direction | Pause, play |
| MENU | The phone's home screen: Android Auto's app list, CarPlay's dashboard (again: its apps) |
| Steering wheel **+**, **−** | Next, previous track |
| Steering wheel send/end | Voice assistant |
| Steering wheel **R/T** | Answer a call |

To go back to the factory navigation, use the **Telephone** button, or the
phone's own exit: Android Auto's **Exit**, or CarPlay's **Car** tile (the
last of its apps), or Preset 2 (Back) on CarPlay's home screen. The phone
keeps running in the background. The **Telephone** button, or the menu's
**AA - CarPlay**, brings it back.

`[ibus.buttons]` in core.toml can give the buttons other actions (see
[The car's buttons](../README.md#the-cars-buttons)).

## Calls

A paired phone's calls play on the car's speakers and use the board's
microphone. Allow **Phone calls** for NavBridge in the phone's Bluetooth
settings. Answer with the steering wheel's **R/T** button or on the screen.
If the caller is too quiet, raise **Calls** in the Audio page.

## Settings, Audio, Video, GNSS and System

On these pages, pressing a row changes its value. Each choice is applied and
saved at once.

| Page | Row | What it does |
| --- | --- | --- |
| Settings | Reverse | The screen in reverse: **PDC** (the parking sensors), **Camera** (the reverse camera), or **None** (the screen stays as it is) |
| Settings | Body | The car drawn on the PDC page, in alphabetical order: Compact, Coupe, E38, E39, E46, E83, E85, E86, Sedan, SUV, Touring. The E codes are BMW models, the others body types for any car |
| Settings | Autoswitch | **On** switches the screen to NavBridge when it starts, from the next drive |
| Settings | GNSS rate | The GPS receiver's positions per second: **1Hz**, **2Hz**, **5Hz** or **10Hz**, at once. Until you choose, the receiver's own rate |
| Audio | Speakers | NavBridge's volume, in steps of 10% |
| Audio | Mic | The microphone's level, in steps of 10% |
| Audio | Calls | The caller's volume, from 0 to +10 dB, in steps of 1 dB |
| Video | UI size | How large Android Auto draws its text and icons: **Small** (more fits), **Normal** or **Large**. A change restarts an active USB or wireless Android Auto session immediately. CarPlay stays connected and keeps its scale. Older board firmware names this row DPI |
| Video | Codec | H264, H265 or AUTO. Changing the preference immediately restarts active CarPlay or USB/wireless Android Auto. AUTO prefers hardware H.264, then hardware H.265, then software H.264. The phone can always use H.264. |
| Video | Display | **16:9** or **4:3**, the screen's shape, at once: the phone's screen starts again in it |
| GNSS | Fix, Sats, Lat, Lon | Whether the receiver has a fix (3D, 2D, No fix, No receiver…), satellites used/seen, and the position |
| System | Pi, CPU, Temp, RAM | The Pi's model, CPU use, temperature and memory |

In the Audio page, pressing **Speakers**, **Mic** or **Calls** opens its
**+** and **−** buttons, with the current level in the bottom-right corner.
**Back** returns to Audio.

## Reverse

In reverse, NavBridge's picture shows what **Reverse** chooses in Settings.
**PDC** shows the car from above, with a colored band where each sensor sees
something: yellow from 60 cm, orange from 30 cm, and red closer. **Camera**
shows the reverse camera. The page leaves when the car leaves reverse, and the
phone's screen comes back.

The screen does not switch to NavBridge by itself in reverse. With the factory
navigation on the screen, press the **Telephone** button to see the page.

## Night mode and driving restrictions

- Android Auto turns to its night colors when the low beam comes on, and back
  to day when it goes off.
- With the car stopped and the handbrake on, Android Auto lifts its driving
  restrictions: the keyboard, long lists and settings work. Moving, or with the
  handbrake off, they come back.

## The car's clock

Each time NavBridge starts, it sets the car's clock and date to the Pi's, once
the Pi has the exact time: from the GPS receiver once it has a fix, or from the
network when the Pi has one. The car's clock changes at the next full minute,
and again at the next start, after a change to or from summer time for
example. The clock shows the Pi's local time, so set the Pi's time zone once,
for example `sudo timedatectl set-timezone Europe/Paris`. To leave the car's
clock alone, set `set_car_clock = false` under `[ibus]` in
`/opt/navbridge/config/core.toml`.

## A car with its own CD changer

With a real CD changer, the radio's CD mode plays that one, so the board's menu
cannot show on the factory screen. NavBridge then shows its own menu on its
picture, where the logo would be. If the factory navigation is on the screen,
press the **Telephone** button to see it.

- Four tiles: **AA - CarPlay** and **Pair phone** on top, **Wireless** and
  **Paired phones** below. Their pages work as in the CD changer menu above.
- Turn the knob to move between tiles and rows, and press it to choose.
  Presets 5 and 6 move up and down. Preset 2, or a page's **Back** row, goes
  back.
- The phone's screen takes over as soon as a phone connects. The phone's own
  exit shows this menu again, and **AA - CarPlay** returns to the phone.
- Settings, Audio, Video, GNSS and System are only in the board's menu. With a
  real CD changer, change them in the settings file (see below).
- The CD changer's input is taken by the real changer, so NavBridge's sound
  needs another input on the radio, such as AUX.

## The settings file

Every choice from the menus is saved in `/var/lib/navbridge/settings.toml` on
the Pi, which also has a few settings with no menu row, such as the PDC
colors. To change one by hand, edit the file over SSH, then run
`sudo systemctl restart navbridge-core`. See
[Configuration](../README.md#configuration).
