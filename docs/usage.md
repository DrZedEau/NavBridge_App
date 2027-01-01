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
`--` until NavBridge answers. Those under **IBUS** come from the car itself, so
they do not wait for the Pi.

| Entry | What it has |
| --- | --- |
| NavBridge | **AA - CarPlay**, **Wireless**, **Pair phone** and **Paired phones** |
| Settings | The reverse screen, the car's drawing, the switch to NavBridge at start, the GPS receiver's rate |
| Audio | Speaker, microphone and call levels |
| Video | The phone's picture: UI size, codec and the display's shape; and NavBridge's color theme |
| GNSS | The GPS receiver: fix, satellites, position |
| System | The Pi: model, CPU, temperature, memory |
| IBUS | The car's own readings: **Car**, **Engine**, **Warnings** and **Request**. Older board firmware has no such entry |

### NavBridge

| Left | Right |
| --- | --- |
| **AA - CarPlay**: switches the screen to NavBridge, with the phone's screen in front | **Pair phone**: lets a new phone pair, for 2 minutes |
| **Wireless**: wireless Android Auto and CarPlay, and the hotspot's password | **Paired phones**: up to four paired phones |

### IBUS

These come from the car, and show `--` when it does not send them.

| Page | What it shows |
| --- | --- |
| Car | Speed, outside temperature, handbrake, and lights: **Off**, **Parking**, **Low** or **High** |
| Engine | RPM, coolant temperature, average consumption (**Avg**) and range. The last two show `--` when the car is set to miles or mpg |
| Warnings | Oil pressure and oil level: **OK** or **Low**. Engine and gearbox: **OK** or **Fault** |
| Request | Battery voltage and oil temperature, which the car gives only when asked: press a row to read it, and again to refresh it |

- With the ignition off, speed, RPM and the warnings show `--`.
- **Oil press Low** is normal with the ignition on and the engine stopped.
- Older cars do not send the oil level and engine warnings. Trust the car's own
  warning lamps and messages first: these rows have not been checked on every
  model.
- The oil temperature is only in the E38, E39, E52 and E53, with an oil sensor.
  The E46 and the Z4 show `--`.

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

### Choose the hotspot's password

NavBridge makes a random password the first time wireless mode is on. To set
your own, you need a computer that reaches the Pi over SSH:

1. Turn **Enable** on once, so that the hotspot exists. Turn it off again if the
   computer reaches the Pi over your home network.
2. On the computer, run this command. In place of `user@pi`, put the Pi's
   account that NavBridge was installed with, and the Pi's name or address. On
   NavBridge's hotspot, the address is 10.42.0.1.

   ```bash
   ssh -t user@pi 'read -rsp Password: P; echo; nmcli connection modify navbridge-hotspot wifi-sec.psk $P && sudo reboot'
   ```

3. At `Password:`, type the new password, which does not show, and press Enter.
   Use 8 to 14 letters and digits. NavBridge replaces a longer one with a random
   one, as the car's screen could not show it.
4. Type your password for the Pi if `sudo` asks for it. The Pi restarts, and
   **Password** shows the new one.

Phones get the new password over Bluetooth. A computer that joined the hotspot
before needs it typed again. Updates of NavBridge keep it; a new installation of
Raspberry Pi OS does not.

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
| Video | UI size | How large the phone draws its text and icons: **Normal** or **Small** (more fits), in Android Auto and CarPlay. A change restarts the active session immediately. Older board firmware names this row DPI |
| Video | Codec | H264, H265 or AUTO. Changing the preference immediately restarts active CarPlay or USB/wireless Android Auto. AUTO prefers hardware H.264, then hardware H.265, then software H.264. The phone can always use H.264. |
| Video | Display | **16:9** or **4:3**, the screen's shape, at once: the phone's screen starts again in it |
| Video | Theme | The color of NavBridge's own screens: **Amber**, **Blue** or **Red**, at once, and of the splash from the next start. Older board firmware has no such row |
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
cannot show on the factory screen. NavBridge then has its own menu, on its
picture: under the logo and the phone's state, a **Connections** button opens
it. If the factory navigation is on the screen, press the **Telephone** button
to see it.

- Press the knob to choose **Connections**. Four tiles show: **AA - CarPlay**
  and **Pair phone** on top, **Wireless** and **Paired phones** below. Their
  pages work as in the CD changer menu above.
- Turn the knob right to go round the tiles clockwise, as in the car's own
  menus, or left to go the other way. On a page, it moves through the rows.
  Press it to choose. Presets 5 and 6 move up and down. Preset 2, or a page's
  **Back** row, goes back.
- From the tiles, preset 2 or **AA - CarPlay** goes back to the logo and the
  phone's state.
- The phone's screen takes over as soon as a phone connects. The phone's own
  exit shows the tiles, and **AA - CarPlay** returns to the phone.
- Settings, Audio, Video, GNSS, System and IBUS are only in the board's menu.
  With a real CD changer, change the settings from your phone or in the settings
  file (see below).
- The CD changer's input is taken by the real changer, so NavBridge's sound
  needs another input on the radio, such as AUX.

## Settings and updates on your phone

A paired Android phone can open NavBridge's settings in its own browser, and
update NavBridge, over Bluetooth: neither device needs Wi-Fi, and there is
nothing to install.

1. On the phone, turn on **Bluetooth tethering**: in the settings, look under
   Network & internet, **Hotspot & tethering**. The phone must be paired and
   connected to NavBridge, and some phones ask for mobile data to be on.
2. Within about 20 seconds, the car's screen shows a QR code and an address. If
   the factory navigation is on the screen, press the **Telephone** button to
   see them.
3. Scan the QR code with the phone's camera, or type the address in its browser.
   The QR code goes from the car's screen once the page is open.

The page has the menu's settings and the paired phones: pair another one,
disconnect or forget one, or **Prefer** one, which NavBridge then calls alone
for wireless mode. A choice applies at once, as in the menu, and both show it.
Turn Bluetooth tethering off when you are done.

- There is no code to type: the phone was trusted when you paired it. Only a
  phone that shares its connection this way reaches the page.
- Any button on the car, or a touch, sends the QR code away too. It does not
  cover Android Auto, CarPlay or NavBridge's own menu while the car moves. To
  see it again, turn Bluetooth tethering off and on.
- While the car moves, NavBridge does not look for the phone's connection. Turn
  tethering on with the car stopped.
- The Pi uses the phone's internet only while the page's **Update** section is
  open, or an update runs.
- Not tested with an iPhone yet.

### Updates

The page's **Update** section updates NavBridge, from GitHub or from a file on
the phone, and the firmware of the board's microcontroller (MCU). Its buttons are grey until you turn on **Maintenance
mode** at the top, with the car standing still and the ignition on.

Maintenance mode ends Android Auto and CarPlay, and none starts while it is on.
Turn it off when you are done. It also goes off by itself when NavBridge
restarts for its update, when you turn Bluetooth tethering off, or 10 minutes
after you closed the page. An update that runs goes on to its end.

- **NavBridge.** The section looks for the newest release on GitHub, over the
  phone's internet unless the Pi has Wi-Fi. **Update** downloads it, about
  10 MB or a little over a minute over Bluetooth, checks it and installs it. Once it runs, you can
  close the page. NavBridge restarts at the end, and the page comes back by
  itself. If the new version does not start, the one before comes back. Your
  settings are kept.
- **NavBridge from a file.** This needs no internet in the car. Beforehand,
  download the archive for your Pi's system from
  [NavBridge's releases](https://github.com/DrZedEau/NavBridge_App/releases) to
  the phone, such as `navbridge-trixie-arm64.tar.gz`, and leave it packed.
  **Choose file** sends it over Bluetooth in a minute or two: keep the page open
  meanwhile. NavBridge checks that the archive is whole and made for its system,
  and shows its version. **Install** then goes on as above.
  - Any version that has this page can be installed, older ones too, and so can
    an archive you built yourself. Only the versions after v0.5.0-beta can
    install from a file: going back to v0.5.0-beta takes that option away.
  - A version that needs a system package the Pi does not have still needs the
    internet. The page then says so, and the version before stays.
  - Install only archives you trust: they get full control of the Pi. Any phone
    paired with NavBridge can send one.
- **Board firmware (MCU).** Each NavBridge comes with the firmware made for it.
  When the board has another one, **Install** writes it in a few seconds. The
  car's buttons and the CD changer input stop meanwhile. If it is cut short, the
  board waits for its firmware: open the section and install it again. Update
  NavBridge first, then the board.

Keep the ignition on until the section says that the update is done.

## The settings file

Every choice from the menus and the settings page is saved in
`/var/lib/navbridge/settings.toml` on the Pi. To change one by hand, edit the file over SSH, then run
`sudo systemctl restart navbridge-core`. See
[Configuration](../README.md#configuration).
