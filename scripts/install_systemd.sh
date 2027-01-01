#!/usr/bin/env bash
# Deploy a release bundle or existing build, with the boot splash. No source
# code or Rust required. The services start at the next boot, not now: with
# wireless mode on, the core turns the Wi-Fi into the hotspot, and an SSH
# session over the home Wi-Fi would drop mid-install. --start starts them now.
set -euo pipefail

ROOT=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
START=0
DRY_RUN=0
FORCE=0
UPDATE=0
SPLASH=1
SPLASH_IMAGE="$ROOT/packaging/splash.png"
# The themes with an image of their own beside it, such as splash-blue.png.
# An image of the owner's has none, and shows with every theme.
SPLASH_THEMES=(blue red)
BIN_DIR="$ROOT/bin"
[[ -d $BIN_DIR ]] || BIN_DIR="$ROOT/target/release"
ARGS=("$@")
while (( $# )); do
  case "$1" in
    --start) START=1; shift ;;
    # The default; still taken.
    --no-start) START=0; shift ;;
    --dry-run) DRY_RUN=1; shift ;;
    --force) FORCE=1; shift ;;
    # For navbridge-update.service. What was chosen at the first install stays:
    # a machine with a desktop, no splash, or another picture for it.
    --update) UPDATE=1; START=1; FORCE=1; shift ;;
    --no-splash) SPLASH=0; shift ;;
    --splash-image) [[ $# -ge 2 ]] || { echo 'Missing image file' >&2; exit 2; }; SPLASH_IMAGE=$(realpath -m -- "$2"); SPLASH_THEMES=(); shift 2 ;;
    --binary-dir) [[ $# -ge 2 ]] || { echo 'Missing binary directory' >&2; exit 2; }; BIN_DIR=$(realpath -m -- "$2"); shift 2 ;;
    --help|-h)
      echo "Usage: $0 [--binary-dir DIR] [--splash-image FILE.png | --no-splash] [--start] [--update] [--dry-run] [--force]"
      echo "Install prebuilt binaries and runtime dependencies, never build the application."
      echo "The services start at the next boot, so that an SSH session over Wi-Fi stays up."
      echo "--start: stop and start them now instead; with wireless mode on, the Wi-Fi becomes"
      echo "  the hotspot, and an SSH session over the home Wi-Fi drops."
      echo "--update: as --start, for a NavBridge already installed: keeps its splash, and downloads"
      echo "  only the packages that are missing."
      echo "--splash-image: show FILE.png while the Pi boots, whatever the theme (default:"
      echo "  packaging/splash.png, 400x240, or the theme's own beside it), stretched to the"
      echo "  panel's size if it differs."
      echo "--no-splash: install without the boot splash, and remove an installed one."
      echo "--force: install on a machine whose desktop (display manager) uses tty1."
      exit 0 ;;
    *) echo "Unknown option: $1" >&2; exit 2 ;;
  esac
done

if (( UPDATE )); then
  [[ -x /opt/navbridge/bin/navbridge-core ]] || { echo "No NavBridge to update: install it first." >&2; exit 1; }
  if [[ ! -f /opt/navbridge/splash.png ]]; then
    SPLASH=0
  elif [[ ! -f /opt/navbridge/splash-blue.png ]] && ! cmp -s "$SPLASH_IMAGE" /opt/navbridge/splash.png; then
    # The owner's. NavBridge's has the themes' beside it, or is the one that
    # every version before them had.
    SPLASH_IMAGE=/opt/navbridge/splash.png
    SPLASH_THEMES=()
  fi
fi

INSTALL_USER=$(id -un)
if [[ $EUID == 0 ]]; then
  INSTALL_USER=${SUDO_USER:-}
  if [[ -z $INSTALL_USER || $INSTALL_USER == root ]]; then
    echo "Run as your normal user, directly or through sudo; a root login has no invoking user." >&2
    exit 1
  fi
fi
[[ $INSTALL_USER =~ ^[a-zA-Z_][a-zA-Z0-9_.-]*\$?$ ]] || { echo "Unsupported account name" >&2; exit 1; }
INSTALL_GROUP=$(id -gn "$INSTALL_USER")
[[ $INSTALL_GROUP =~ ^[a-zA-Z_][a-zA-Z0-9_.-]*\$?$ ]] || exit 1
INSTALL_HOME=$(getent passwd "$INSTALL_USER" | cut -d: -f6)
[[ -d $INSTALL_HOME ]] || { echo "Invoking user has no home directory" >&2; exit 1; }
# A desktop's display manager owns the display that the UI service takes.
DESKTOP=0
if systemctl is-enabled --quiet display-manager.service 2>/dev/null; then DESKTOP=1; fi

STAGE=$(mktemp -d)
trap 'rm -rf -- "$STAGE"' EXIT
# The settings page's helper comes last: the core and the UI run without it.
UNITS=(navbridge-core navbridge-ui navbridge-helper)
for unit in "${UNITS[@]}"; do
  sed -e "s/@USER@/$INSTALL_USER/g" -e "s/@GROUP@/$INSTALL_GROUP/g" \
    "$ROOT/packaging/$unit.service" > "$STAGE/$unit.service"
done
# The page starts this one when it is asked to, and nothing else does.
UPDATE_UNIT=navbridge-update
sed -e "s/@USER@/$INSTALL_USER/g" "$ROOT/packaging/$UPDATE_UNIT.service" > "$STAGE/$UPDATE_UNIT.service"
FIRMWARE="$ROOT/firmware/navbridge-cm4-mcu.bin"
POLKIT_RULES=(50-navbridge-wifi.rules 51-navbridge-power.rules 52-navbridge-update.rules)
# bluez-alsa takes the phone's calls as a hands-free device; the core plays them.
CALL_PACKAGES=(bluez bluez-alsa-utils libasound2-plugin-bluez)
for rule in "${POLKIT_RULES[@]}"; do
  sed -e "s/@USER@/$INSTALL_USER/g" "$ROOT/packaging/$rule" > "$STAGE/$rule"
done
APPS=("${UNITS[@]}")
if (( SPLASH )); then APPS+=(navbridge-splash); fi
# The boot splash: the image on the panel from the moment the display driver
# starts until the UI takes the display.
SPLASH_FILES=(/etc/udev/rules.d/60-navbridge-splash.rules /etc/systemd/system/navbridge-splash.service
  /opt/navbridge/bin/navbridge-splash /opt/navbridge/splash.png
  /opt/navbridge/splash-blue.png /opt/navbridge/splash-red.png)
SPLASH_IMAGES=("$SPLASH_IMAGE")
for theme in "${SPLASH_THEMES[@]}"; do SPLASH_IMAGES+=("${SPLASH_IMAGE%.png}-$theme.png"); done
if (( DRY_RUN )); then
  echo "User: $INSTALL_USER; group: $INSTALL_GROUP; home: $INSTALL_HOME"
  echo "Source: $ROOT; binaries: /opt/navbridge/bin; configuration: /opt/navbridge/config"
  echo "Prebuilt binaries: $BIN_DIR"
  echo "Will install runtime dependencies and USB rules; no compilation or Rust installation."
  echo "Will preserve existing config and enable ${UNITS[*]}."
  echo "Will let $INSTALL_USER switch the Wi-Fi hotspot through NetworkManager (polkit rule)."
  echo "Will let $INSTALL_USER shut the Pi down when the car's ignition stays off (polkit rule)."
  echo "Will let $INSTALL_USER start $UPDATE_UNIT.service, which installs NavBridge's newest release or an archive sent from the phone (polkit rule)."
  echo "Will install ${CALL_PACKAGES[*]} and run bluez-alsa as the hands-free device for calls only (no A2DP); bluealsa-aplay off."
  if (( SPLASH )); then
    echo "Will show $SPLASH_IMAGE on the panel while the Pi boots: navbridge-splash.service, started by udev when /dev/fb0 appears."
    if (( ${#SPLASH_THEMES[@]} )); then echo "With these themes, the image of their own beside it: ${SPLASH_THEMES[*]}."; fi
  else
    echo "Will not install the boot splash, and will remove ${SPLASH_FILES[*]} if there."
  fi
  echo "Will disable getty@tty1 so NavBridge owns the dedicated display."
  if (( START )); then
    echo "Will stop and start these services now."
  else
    echo "Will start these services at the next boot; a running NavBridge keeps its old binaries until then."
  fi
  if (( DESKTOP )); then
    echo "This machine runs a desktop: the install stops unless --force is given."
  fi
  cat "$STAGE"/*.service
  exit 0
fi
if [[ $EUID != 0 ]]; then
  # Recreate staging under root after sudo; keep the original user's identity.
  rm -rf -- "$STAGE"
  exec sudo -- "$0" "${ARGS[@]}"
fi
# The ELF machine of this computer's binaries: 64-bit ARM (the Pi) or x86-64.
case $(uname -m) in
  aarch64) MACHINE='183 0'; MACHINE_NAME='64-bit ARM' ;;
  x86_64) MACHINE='62 0'; MACHINE_NAME='x86-64' ;;
  *) echo "Unsupported processor: $(uname -m) (supported: aarch64, x86_64)." >&2; exit 1 ;;
esac
command -v apt-get >/dev/null || { echo "A Debian or Ubuntu system is required." >&2; exit 1; }
[[ -d /run/systemd/system ]] || { echo "A booted systemd system is required." >&2; exit 1; }
if (( DESKTOP && ! FORCE )); then
  echo "A desktop (display manager) uses this machine's display, which the UI service would take." >&2
  echo "For development, run ./scripts/run_desktop.sh instead; on a dedicated kiosk, rerun with --force." >&2
  exit 1
fi

if (( START )) && [[ $(tty 2>/dev/null || true) == /dev/tty1 ]]; then
  START=0
  echo "Installing from tty1: services will start on next boot to keep this installation session alive."
fi

for app in "${APPS[@]}"; do
  [[ -f $BIN_DIR/$app ]] || { echo "Missing $BIN_DIR/$app. Supply a published release or build it separately." >&2; exit 1; }
  # Reject scripts and binaries for the wrong CPU before invoking ldd.
  header=$(od -An -tx1 -N6 "$BIN_DIR/$app" | tr -d ' \n')
  machine=$(od -An -tu1 -j18 -N2 "$BIN_DIR/$app" | xargs)
  [[ $header == 7f454c460201 && $machine == "$MACHINE" ]] || { echo "$app is not a $MACHINE_NAME ELF binary for this computer." >&2; exit 1; }
done
[[ -f $FIRMWARE ]] || { echo "Missing the board's firmware, $FIRMWARE" >&2; exit 1; }
if (( SPLASH )); then
  for image in "${SPLASH_IMAGES[@]}"; do
    [[ -f $image ]] || { echo "Missing splash image $image" >&2; exit 1; }
    "$BIN_DIR/navbridge-splash" --check "$image"
  done
fi
if [[ -f $ROOT/release.info ]]; then
  expected=$(sed -n 's/^os_codename=//p' "$ROOT/release.info")
  actual=$(. /etc/os-release; printf '%s' "${VERSION_CODENAME:-}")
  [[ $expected == "$actual" ]] || { echo "This release targets $expected; this OS is $actual. Download the matching release." >&2; exit 1; }
  expected=$(sed -n 's/^architecture=//p' "$ROOT/release.info")
  actual=$(dpkg --print-architecture)
  [[ -z $expected || $expected == "$actual" ]] || { echo "This release is for $expected; this computer is $actual." >&2; exit 1; }
fi
if (( UPDATE )); then
  "$ROOT/scripts/install_runtime_deps.sh" --missing
  there=$(dpkg-query -W -f '${db:Status-Status}\n' "${CALL_PACKAGES[@]}" 2>/dev/null | grep -cx installed || true)
  if (( there < ${#CALL_PACKAGES[@]} )); then
    { apt-get update && apt-get install -y --no-install-recommends "${CALL_PACKAGES[@]}"; } ||
      { echo "it needs system packages from the internet: ${CALL_PACKAGES[*]}" >&2; exit 1; }
  fi
else
  "$ROOT/scripts/install_runtime_deps.sh"
  apt-get install -y --no-install-recommends "${CALL_PACKAGES[@]}"
fi
# Only the hands-free profile, and only CVSD: the wideband codecs this
# bluez-alsa has are turned off.
CODECS=""
for codec in mSBC LC3-SWB; do
  if bluealsa --help 2>&1 | grep -q "$codec"; then CODECS+=" -c -$codec"; fi
done
sed -e "s/@CODECS@/$CODECS/" "$ROOT/packaging/bluealsa-navbridge.conf" > "$STAGE/bluealsa-navbridge.conf"
for app in "${APPS[@]}"; do
  if ! libraries=$(ldd "$BIN_DIR/$app" 2>&1) || [[ $libraries == *'not found'* ]]; then
    printf 'Incompatible or missing runtime libraries for %s:\n%s\n' "$app" "$libraries" >&2
    exit 1
  fi
done

for group in plugdev audio dialout video render input; do
  getent group "$group" >/dev/null || groupadd --system "$group"
done
# SupplementaryGroups in each unit applies immediately without changing login groups.
install -d -m 0755 /opt/navbridge/bin /opt/navbridge/config /opt/navbridge/firmware
BACKUP="/var/backups/navbridge/$(date +%Y%m%d-%H%M%S)-$$"
install -d -m 0700 "$BACKUP"
for unit in "${UNITS[@]}"; do
  if [[ -f /etc/systemd/system/$unit.service ]]; then
    cp -a "/etc/systemd/system/$unit.service" "$BACKUP/"
  fi
  if [[ -f /opt/navbridge/bin/$unit ]]; then cp -a "/opt/navbridge/bin/$unit" "$BACKUP/"; fi
  # Atomic replacement works while the old process runs on until the reboot.
  install -m 0755 "$BIN_DIR/$unit" "/opt/navbridge/bin/$unit.new"
  mv -f "/opt/navbridge/bin/$unit.new" "/opt/navbridge/bin/$unit"
done
# For the settings page to write to the board; nothing is written now.
install -m 0644 "$FIRMWARE" /opt/navbridge/firmware/navbridge-cm4-mcu.bin
PRESERVED=0
# Older installations already keep these preferences here.
if [[ ! -e /var/lib/navbridge/settings.toml ]]; then
  install -d -o "$INSTALL_USER" -g "$INSTALL_GROUP" -m 0750 /var/lib/navbridge
  install -o "$INSTALL_USER" -g "$INSTALL_GROUP" -m 0640 "$ROOT/config/settings.toml" /var/lib/navbridge/settings.toml
else
  echo "Preserving /var/lib/navbridge/settings.toml"
  PRESERVED=1
fi
for config in core frontend keyboard; do
  if [[ ! -e /opt/navbridge/config/$config.toml ]]; then
    source_config="$ROOT/config/$config.toml"
    [[ ! -f /etc/navbridge/$config.toml ]] || source_config="/etc/navbridge/$config.toml"
    install -m 0644 "$source_config" "/opt/navbridge/config/$config.toml"
  else
    echo "Preserving /opt/navbridge/config/$config.toml"
    PRESERVED=1
  fi
done
# Templates use /run/navbridge, not the developer launcher's temporary sockets.
# Fail rather than silently rewriting existing customized configurations.
for config in core frontend; do
  if ! grep -Eq '^[[:space:]]*socket_path[[:space:]]*=[[:space:]]*"/run/navbridge/core.sock"[[:space:]]*(#.*)?$' "/opt/navbridge/config/$config.toml"; then
    echo "Set socket_path = \"/run/navbridge/core.sock\" in /opt/navbridge/config/$config.toml and rerun," >&2
    echo "or load its defaults first: $ROOT/scripts/reset_config.sh $config" >&2
    exit 1
  fi
done
if [[ ! -e /opt/navbridge/config/display.env ]]; then
  if [[ -f /etc/navbridge/display.env ]]; then
    install -m 0644 /etc/navbridge/display.env /opt/navbridge/config/display.env
  else
    printf '%s\n' '# Optional: SLINT_DRM_OUTPUT, SLINT_DRM_MODE, SLINT_KMS_ROTATION, RUST_LOG' > /opt/navbridge/config/display.env
  fi
fi

install -d -m 0755 /etc/polkit-1/rules.d
for rule in "${POLKIT_RULES[@]}"; do
  if [[ -f /etc/polkit-1/rules.d/$rule ]]; then cp -a "/etc/polkit-1/rules.d/$rule" "$BACKUP/"; fi
  install -m 0644 "$STAGE/$rule" "/etc/polkit-1/rules.d/$rule"
done

for unit in "${UNITS[@]}" "$UPDATE_UNIT"; do
  systemd-analyze verify "$STAGE/$unit.service"
  install -m 0644 "$STAGE/$unit.service" "/etc/systemd/system/$unit.service"
done
install -d -m 0755 /etc/systemd/system/bluealsa.service.d
install -m 0644 "$STAGE/bluealsa-navbridge.conf" /etc/systemd/system/bluealsa.service.d/navbridge.conf

HAD_SPLASH=0
for file in "${SPLASH_FILES[@]}"; do
  if [[ -f $file ]]; then cp -a "$file" "$BACKUP/"; HAD_SPLASH=1; fi
done
if (( SPLASH )); then
  install -m 0755 "$BIN_DIR/navbridge-splash" /opt/navbridge/bin/navbridge-splash.new
  mv -f /opt/navbridge/bin/navbridge-splash.new /opt/navbridge/bin/navbridge-splash
  install -m 0644 "$SPLASH_IMAGE" /opt/navbridge/splash.png.new
  mv -f /opt/navbridge/splash.png.new /opt/navbridge/splash.png
  rm -f -- /opt/navbridge/splash-blue.png /opt/navbridge/splash-red.png
  for theme in "${SPLASH_THEMES[@]}"; do
    install -m 0644 "${SPLASH_IMAGE%.png}-$theme.png" "/opt/navbridge/splash-$theme.png"
  done
  install -m 0644 "$ROOT/packaging/navbridge-splash.service" /etc/systemd/system/navbridge-splash.service
  install -m 0644 "$ROOT/packaging/60-navbridge-splash.rules" /etc/udev/rules.d/60-navbridge-splash.rules
  systemd-analyze verify /etc/systemd/system/navbridge-splash.service
elif (( HAD_SPLASH )); then
  rm -f -- "${SPLASH_FILES[@]}"
  # The text console draws on the panel again.
  for console in /sys/class/vtconsole/vtcon*; do
    if grep -q 'frame buffer' "$console/name" 2>/dev/null; then echo 1 > "$console/bind" || true; fi
  done
fi
udevadm control --reload-rules
systemctl daemon-reload
# The phone's media comes through Android Auto, not bluez-alsa's player.
systemctl disable --now bluealsa-aplay.service 2>/dev/null || true
systemctl enable bluealsa.service
systemctl disable getty@tty1.service
systemctl enable "${UNITS[@]}"
if (( START )); then
  systemctl stop "${UNITS[@]}"
  if pgrep -x navbridge-core >/dev/null || pgrep -x navbridge-ui >/dev/null; then
    echo "Stop the manually launched NavBridge app, then rerun this installer to finish startup." >&2
    exit 1
  fi
  # Without it, calls stay on the phone; NavBridge works on.
  systemctl restart bluealsa.service || echo "bluez-alsa did not start: calls stay on the phone." >&2
  systemctl start "${UNITS[@]}"
  sleep 3
  for unit in "${UNITS[@]}"; do
    if ! systemctl is-active --quiet "$unit.service"; then
      journalctl "${UNITS[@]/#/--unit=}" -n 60 --no-pager
      exit 1
    fi
  done
fi
echo "Installed for $INSTALL_USER. Configuration: /opt/navbridge/config; backups: $BACKUP"
echo "Logs: journalctl ${UNITS[*]/#/-u } -f"
echo "Restart: sudo systemctl restart ${UNITS[*]}"
if (( PRESERVED )); then
  echo "Existing configuration kept. For this version's defaults instead: $ROOT/scripts/reset_config.sh"
fi
if (( SPLASH )); then
  if [[ -r /sys/class/graphics/fb0/virtual_size ]]; then
    echo "Boot splash: the panel's framebuffer is $(tr ',' 'x' < /sys/class/graphics/fb0/virtual_size); the splash is stretched to it."
  fi
  echo "Boot splash installed: /opt/navbridge/splash.png, from the next boot."
else
  echo "No boot splash: the text console draws on the panel while the Pi boots."
fi
if (( ! START )); then
  echo "Services enabled for the next boot; a running NavBridge keeps its old binaries until then."
  echo "Reboot when ready: sudo reboot. With wireless mode on, the Pi then comes up as its hotspot (10.42.0.1)."
fi
