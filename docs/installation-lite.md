# NavBridge on Raspberry Pi OS Lite

Use 64-bit Raspberry Pi OS Lite on a Raspberry Pi 4 or 5, or a Compute Module 4 or 5, with a working KMS display. On the NavBridge CM4 board, [set up the Pi](https://github.com/DrZedEau/NavBridge_CM4/blob/dev/documentation/setup.md) first.

There are two ways to install NavBridge:

1. **[Install the latest release](#install-the-latest-release-recommended)** (recommended). It is ready to run, with nothing to compile.
2. **[Build it from source](#build-from-source-for-development)**. This is for developing NavBridge, and not recommended for everyday use: it adds a compiler and Rust to the Pi, takes much longer, and the source can hold changes that are not in a release yet.

Either way, the Pi must be online. Work as your normal user, not as `root`; the scripts ask for your password when they need `sudo`.

> [!NOTE]
> Wireless mode is on as shipped: once NavBridge runs, the Pi's Wi-Fi is its own hotspot, `NavBridge-XXXX`, and no longer on your home network. To reach the Pi over SSH then, join the hotspot with the password that the CD changer menu shows (**Wireless**, **Password**), and use 10.42.0.1. To keep the home Wi-Fi instead, set `wireless_android_auto = false` in `config/settings.toml`, in the folder you install from, before the first install.

## Install the latest release (recommended)

The releases are for Raspberry Pi OS Lite **Trixie**, 64-bit. Download the newest one and install it:

```bash
cd ~
curl -fLO https://github.com/DrZedEau/NavBridge_App/releases/latest/download/navbridge-trixie-arm64.tar.gz
tar -xzf navbridge-trixie-arm64.tar.gz
cd navbridge
./scripts/install_systemd.sh
```

Then restart the Pi, and NavBridge starts:

```bash
sudo reboot
```

You can also download the archive from [NavBridge's releases page](https://github.com/DrZedEau/NavBridge_App/releases) on a computer, copy it to the Pi with `scp navbridge-trixie-arm64.tar.gz user@pi:`, and go on from `tar`.

To update later, use the [Update section of the settings page on your phone](usage.md#updates), or run the same commands again. Your settings are kept.

## Build from source (for development)

This needs `git`: if the Pi does not have it, run `sudo apt-get install git`.

```bash
cd ~
git clone https://github.com/DrZedEau/NavBridge_App.git
cd NavBridge_App
./scripts/install_build_deps.sh
./scripts/build_kms.sh
./scripts/run_kms.sh
```

`run_kms.sh` runs the build on the display without installing it; stop it with Ctrl+C. To install it as a service, and restart the Pi:

```bash
./scripts/install_systemd.sh
sudo reboot
```

Build as your normal user, without sudo. The dependency installer requests sudo but installs Rust for the invoking account. Missing `Cargo.lock` is generated on the first build; retain it with the source. Subsequent builds use `--locked`. The manual runner escalates for direct KMS/input access, refuses to compete with another NavBridge process, and stops both children when either exits.

To update, run `git pull`, then `build_kms.sh` and `install_systemd.sh` again. An update from the phone's page replaces your build with a release.

## Scripts

| Script | Purpose |
| --- | --- |
| `install_build_deps.sh` | Native build tools, Rust, runtime libraries and USB udev rules. |
| `build_kms.sh` | Build KMS binaries and assemble a publishable release archive. |
| `run_kms.sh` | Run the locally built core and UI with temporary config and process cleanup. |
| `install_systemd.sh` | Install prebuilt binaries, runtime dependencies, udev rules, three services and the boot splash, which start at the next boot (`--start`: now), and the update service that the phone's page starts. Never compiles. |
| `reset_config.sh` | Load this version's default configuration files into an installed NavBridge, keeping the ones replaced. |
| `install_runtime_deps.sh` | Runtime libraries, GPSD and udev rules only; no compiler or Rust. On a Pi, also chrony, which sets the clock from the GNSS receiver. |

## What the installer does

Both ways install with `install_systemd.sh`. It enables the services for the next boot and does not start them, so an SSH session stays up: reboot when ready. A NavBridge already running keeps its old binaries until then; `--start` stops and starts the services at once instead. The installer takes binaries from `bin/` in a release, or `target/release/` in a checkout. Override with `--binary-dir /path/to/binaries` when needed. It never builds or downloads the application binaries. It installs runtime apt packages from the OS repositories; shared system libraries remain in the OS library directories.

Installed layout:

```text
/opt/navbridge/bin/navbridge-core
/opt/navbridge/bin/navbridge-ui
/opt/navbridge/bin/navbridge-helper
/opt/navbridge/bin/navbridge-splash
/opt/navbridge/firmware/navbridge-cm4-mcu.bin
/opt/navbridge/splash.png
/opt/navbridge/config/core.toml
/opt/navbridge/config/frontend.toml
/opt/navbridge/config/keyboard.toml
/opt/navbridge/config/display.env
```

Systemd units are installed in `/etc/systemd/system/` with the invoking account as `User` and its primary group as `Group`, including when invoked through sudo. Direct root logins are rejected. Hardware groups are assigned through the services.

The installer also adds `/etc/polkit-1/rules.d/50-navbridge-wifi.rules`, which lets that account switch the Wi-Fi between the wireless Android Auto hotspot and the home network through NetworkManager, `51-navbridge-power.rules`, which lets it shut the Pi down once the car's ignition stays off, and `52-navbridge-update.rules`, which lets it start `navbridge-update.service`. On a Pi, chrony replaces systemd-timesyncd and sets the clock from the GNSS receiver, through GPSD, as well as from the network when there is one: `/etc/chrony/conf.d/navbridge-gnss.conf`, and GPSD runs from boot (`GPSD_OPTIONS="-n"` in `/etc/default/gpsd`). `chronyc sources` shows whether `GPS` sets the clock. The preferences (wireless mode, the projection's UI size and video codec, the audio codec's volume and microphone gain, the call volume, the theme, the aspect ratio, the default phone, the automatic switch, the reverse view, the car it draws and the GNSS rate) are in `/var/lib/navbridge/settings.toml`: edit it and restart the core. The display has no settings screen; the CD changer menu and the settings page on the phone also write the file.

Existing config under `/opt/navbridge/config` is preserved. For upgrades from the previous layout, existing `/etc/navbridge/*.toml` files are copied into the new directory if it has no corresponding file. Future edits belong under `/opt/navbridge/config`. Both core and frontend socket paths must be `/run/navbridge/core.sock`. Previous installed binaries and units are saved under `/var/backups/navbridge/`.

### Default configuration after an update

Because an update keeps the config already there, a file from an older version can hold a key or a value that the new app no longer takes; the core or the UI then stops as it starts, with the reason in `journalctl -u navbridge-core -u navbridge-ui`. To load the defaults of the version just installed, run from its folder:

```bash
./scripts/reset_config.sh --dry-run
./scripts/reset_config.sh
sudo systemctl restart navbridge-core navbridge-ui
```

It replaces core.toml, frontend.toml, keyboard.toml and settings.toml, prints each setting that differed, and keeps the old files in `/var/backups/navbridge/`; `display.env` stays. settings.toml holds the choices made in the menu, such as the screen layout and the preferred phone: to keep them, run `./scripts/reset_config.sh core frontend keyboard`. Paired phones stay paired. The default settings turn wireless mode on, so a Pi on the home Wi-Fi becomes the hotspot once NavBridge restarts; the script says so when that applies.

The UI reserves tty1 and disables its login console. SSH and other terminals remain available. From tty1, `--start` is ignored: the app starts at the next boot. Panel overlays, timings and boot configuration are not modified (the boot splash, below, draws through the framebuffer).

## Boot splash

The installer also shows `packaging/splash.png` (400x240) on the panel from the moment the display driver starts, a few seconds into the boot, until the UI draws over it. It installs `/opt/navbridge/bin/navbridge-splash` and `/opt/navbridge/splash.png`, `navbridge-splash.service`, and a udev rule (`60-navbridge-splash.rules`) that starts it as soon as `/dev/fb0` appears. The program reads the framebuffer's size and pixel format, stretches the image to fill the panel, and stops the kernel's text console from drawing over it. The image stays in the framebuffer, so it should also come back whenever the UI gives the display up, such as while the Pi shuts down.

Use another image with `./scripts/install_systemd.sh --splash-image my-splash.png`; make it the panel's size (320x240 for a 4:3 panel) so that it is not stretched. To see it without rebooting, over SSH: `sudo systemctl stop navbridge-ui`, `sudo systemctl start navbridge-splash`, then `sudo systemctl start navbridge-ui`. `./scripts/install_systemd.sh --no-splash` installs without it, and removes an installed one, so the text console draws on the panel again.

## Preview, start at once, and manage services

```bash
./scripts/install_systemd.sh --dry-run
./scripts/install_systemd.sh --start
./scripts/install_runtime_deps.sh --dry-run
sudo systemctl restart navbridge-core navbridge-ui
sudo systemctl stop navbridge-helper navbridge-ui navbridge-core
systemctl status navbridge-core navbridge-ui navbridge-helper
journalctl -u navbridge-core -u navbridge-ui -u navbridge-helper -f
```

`navbridge-helper` serves the settings and update page to a phone over Bluetooth ("Settings and updates on your phone" in `docs/usage.md`). NavBridge runs without it: to leave it out, run `sudo systemctl disable --now navbridge-helper`. An update enables it again.

`navbridge-update.service` installs the newest release from GitHub, or an archive that the page sent from the phone, and only the page starts it. It runs that version's own `install_systemd.sh --update`, which keeps the configuration and the splash chosen before, and downloads only the packages that are missing. If the installer fails, or the services do not keep running for 10 seconds within a minute, the version before comes back, with its settings. To follow it: `journalctl -u navbridge-update -f`. To update by hand instead, install the new release as above.

For a 320x240 panel, choose **Video → Display** in the menu or set `aspect_ratio = "4:3"` in `/var/lib/navbridge/settings.toml`. Dry runs do not install or activate anything. Without `--start` the app is enabled for the next boot, and processes already running keep their old binaries until then; GPSD's socket is still enabled immediately. `--start` stops and starts the services at once, over SSH too: with wireless mode on, a session over the home Wi-Fi then drops. Stop manually launched apps before starting services. `--no-start`, the former option, is still taken and changes nothing. Optional Slint display settings belong in `/opt/navbridge/config/display.env`.

To restore the tty1 login console:

```bash
sudo systemctl disable --now navbridge-helper navbridge-ui navbridge-core
sudo systemctl enable --now getty@tty1
```

Package installation requires internet access. A full clean-OS install and reboot test remains necessary before publishing a release.

## Publish a release

The build produces `dist/navbridge-<bookworm-or-trixie>-arm64.tar.gz` and an unpacked `dist/navbridge/` containing:

```text
bin/navbridge-core
bin/navbridge-ui
bin/navbridge-helper
bin/navbridge-splash
firmware/navbridge-cm4-mcu.bin
firmware/README.md
firmware/LICENSE
config/*.toml
packaging/*.service
packaging/70-navbridge-android.rules
packaging/71-navbridge-ibus.rules
packaging/50-navbridge-wifi.rules
packaging/51-navbridge-power.rules
packaging/52-navbridge-update.rules
packaging/60-navbridge-splash.rules
packaging/bluealsa-navbridge.conf
packaging/chrony-navbridge-gnss.conf
packaging/splash.png
scripts/install_systemd.sh
scripts/install_runtime_deps.sh
scripts/reset_config.sh
release.info
README.md
THIRD_PARTY_NOTICES.md
LICENSE
LICENSE-LGPL-3.0
```

Publish the complete archive. It contains the binaries, config and installation assets; users do not need source code, Cargo, Rust or development headers. Separate builds are required for Bookworm and Trixie because their FFmpeg/glibc versions differ. The installer checks the release's OS label, ARM64 ELF headers and available dynamic libraries. Existing unpacked bundles are moved aside on repeat builds, and the three newest of them are kept.

NavBridge's update page offers each release from then on, betas too, and the [install command](#install-the-latest-release-recommended) downloads the latest one, so:

- Keep the archive's name: the page looks for `navbridge-<codename>-arm64.tar.gz` for its own system, and passes over releases without it. An archive sent from the phone may have any name.
- On GitHub, leave **Set as a pre-release** unticked and tick **Set as the latest release**, for a beta too. Otherwise the install command keeps giving the release before.
- Commit and push before you build. The build notes its commit, and GitHub's comparison of that commit with the release's tag says whether the release is newer. Tagging after the build is fine. For a copy of the source without its git history, set `NAVBRIDGE_VERSION` and `NAVBRIDGE_COMMIT` for `build_kms.sh`.
- For new board firmware, replace `firmware/navbridge-cm4-mcu.bin` first (see `firmware/README.md`).

## Android Auto

Connect the Android phone directly to the Pi USB host port using a data cable.
Wireless mode is on as shipped (`wireless_android_auto = true` in
`/var/lib/navbridge/settings.toml`), so paired phones reconnect through the
hotspot, and so is wireless CarPlay (`[carplay]` in core.toml). The CD changer
menu's Wireless, Enable turns wireless mode off and on. Pair new phones with
the menu's Pair phone, or from a terminal with `bluetoothctl`.
Set `reverse_view` to `"camera"`, `"pdc"` or `"none"` in the same file.
Restart the services after editing configuration. Configure `[projection]` and `[android_auto]`
in core.toml; unknown settings stop
the core with an error. Music, navigation and assistant audio use the USB codec.
A paired phone's calls play on the car's speakers and microphone over Bluetooth
hands-free: the installer runs bluez-alsa for that profile only. A connected
GNSS receiver's position is sent to Android Auto.

The core reads the car's I-Bus from the carrier board's microcontroller through the
`dialout` group; `[ibus] device` in core.toml names its serial port.

The Android USB rules grant plugdev access to AOA, to any device showing a
file-transfer or ADB interface, and to common phone vendors; for a phone that is
still refused, add its vendor, then replug the phone.
OpenSSL runtime libraries are included in the runtime dependency installer.
