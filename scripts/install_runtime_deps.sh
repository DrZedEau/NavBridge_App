#!/usr/bin/env bash
# Runtime libraries only: no Rust, compiler, or development headers.
# Raspberry Pi OS (bookworm, trixie), and other Debian or Ubuntu releases for
# development.
set -euo pipefail
ROOT=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
MISSING=false
case "${1:-}" in
  --help|-h)
    echo "Usage: $0 [--dry-run | --missing]"
    echo "--missing: install only the packages that are not there yet, and download nothing"
    echo "  when all are, as for an update over a phone's connection."
    exit 0 ;;
  --missing) MISSING=true ;;
  --dry-run|'') ;;
  *) echo "Unknown argument: $1" >&2; exit 2 ;;
esac
[[ $# -le 1 ]] || exit 2
command -v apt-get >/dev/null && command -v dpkg >/dev/null || { echo 'Requires a Debian or Ubuntu system (apt and dpkg).' >&2; exit 1; }
if [[ ${1:-} != --dry-run ]] && (( EUID != 0 )); then exec sudo -- "$0" "$@"; fi
# Read the OS release without executing a release-bundle supplied file.
CODENAME=$(. /etc/os-release; printf '%s' "${VERSION_CODENAME:-}")
# The runtime library that a development package depends on, as this release
# names it: libavcodec62 for libavcodec-dev on Ubuntu 26.10.
runtime_of() {
  apt-cache depends "$1" 2>/dev/null \
    | awk -v name="$2" '$1 ~ /^[|]?Depends:$/ && $2 ~ "^" name "[0-9]" { print $2; exit }'
}
# Fresh package lists, unless only looking, or perhaps installing nothing.
[[ ${1:-} == --dry-run ]] || $MISSING || apt-get update
case "$CODENAME" in
  trixie) MEDIA=(libssl3t64 libasound2t64 libavcodec61 libavutil59 libswscale8) ;;
  bookworm) MEDIA=(libssl3 libasound2 libavcodec59 libavutil57 libswscale6) ;;
  *)
    # Other Debian and Ubuntu releases: ask apt.
    MEDIA=()
    for pair in libssl-dev:libssl libasound2-dev:libasound libavcodec-dev:libavcodec \
        libavutil-dev:libavutil libswscale-dev:libswscale; do
      library=$(runtime_of "${pair%%:*}" "${pair#*:}")
      [[ -n $library ]] || { echo "Cannot find the runtime library of ${pair%%:*} on $CODENAME." >&2; exit 1; }
      MEDIA+=("$library")
    done ;;
esac
# The KMS UI renders in software: no X11, Wayland, EGL or GBM libraries.
# Carlito, Calibri's free look-alike, is the splash's status font. The settings
# page's updates use curl, and dfu-util for the board's firmware.
PACKAGES=("${MEDIA[@]}" libc6 libstdc++6 libgcc-s1 libusb-1.0-0 libudev1 libinput10
  libxkbcommon0 libdrm2 libfontconfig1 libfreetype6 fonts-dejavu-core fonts-crosextra-carlito
  gpsd gpsd-clients udev procps ca-certificates curl dfu-util)
RULES=(70-navbridge-android.rules 71-navbridge-ibus.rules)
# On the Pi in the car, the clock follows the GNSS receiver: chrony, which
# replaces systemd-timesyncd, takes GPSD's time as well as network time. A
# development PC keeps its own time service.
GNSS_TIME=false
if [[ -r /proc/device-tree/model ]] && tr -d '\0' < /proc/device-tree/model | grep -q 'Raspberry Pi'; then
  GNSS_TIME=true
  PACKAGES+=(chrony)
fi
CHRONY_CONF=chrony-navbridge-gnss.conf
if [[ ${1:-} == --dry-run ]]; then
  printf 'Runtime packages for %s (%s):\n' "${CODENAME:-unknown}" "$(dpkg --print-architecture)"
  printf '%s\n' "${PACKAGES[@]}"
  echo 'Also installs Android phone and I-Bus board udev rules, creates hardware groups and enables GPSD USB hotplug.'
  if $GNSS_TIME; then
    echo 'On this Raspberry Pi, chrony replaces systemd-timesyncd and sets the clock from the GNSS receiver too:'
    echo "/etc/chrony/conf.d/navbridge-gnss.conf, and GPSD runs from boot (GPSD_OPTIONS=\"-n\")."
  else
    echo 'Not a Raspberry Pi: the clock stays with this computer'\''s own time service.'
  fi
  exit 0
fi
for rule in "${RULES[@]}"; do
  [[ -f $ROOT/packaging/$rule ]] || { echo "Missing packaging/$rule" >&2; exit 1; }
done
if $GNSS_TIME && [[ ! -f $ROOT/packaging/$CHRONY_CONF ]]; then
  echo "Missing packaging/$CHRONY_CONF" >&2
  exit 1
fi
if $MISSING; then
  WANTED=()
  for package in "${PACKAGES[@]}"; do
    [[ $(dpkg-query -W -f '${db:Status-Status}' "$package" 2>/dev/null) == installed ]] || WANTED+=("$package")
  done
  if (( ${#WANTED[@]} )); then
    # An update without internet: the settings page shows the last line.
    { apt-get update && apt-get install -y --no-install-recommends "${WANTED[@]}"; } ||
      { echo "it needs system packages from the internet: ${WANTED[*]}" >&2; exit 1; }
  fi
else
  apt-get install -y --no-install-recommends "${PACKAGES[@]}"
fi
for group in plugdev audio video render input; do
  getent group "$group" >/dev/null || groupadd --system "$group"
done
for rule in "${RULES[@]}"; do
  install -m 0644 "$ROOT/packaging/$rule" "/etc/udev/rules.d/$rule"
done
udevadm control --reload-rules
udevadm trigger --subsystem-match=usb --action=change
udevadm settle
if [[ -f /etc/default/gpsd ]]; then
  if grep -q '^USBAUTO=' /etc/default/gpsd; then
    sed -i 's/^USBAUTO=.*/USBAUTO="true"/' /etc/default/gpsd
  else
    printf '\nUSBAUTO="true"\n' >> /etc/default/gpsd
  fi
  # For chrony, GPSD reads the receiver from boot (-n), not only once a client
  # such as navbridge-core asks for fixes.
  if $GNSS_TIME; then
    options=$(sed -n 's/^GPSD_OPTIONS=//p' /etc/default/gpsd | tail -n 1 | sed 's/^"\(.*\)"$/\1/')
    if [[ " $options " != *" -n "* ]]; then
      options="-n${options:+ $options}"
      if grep -q '^GPSD_OPTIONS=' /etc/default/gpsd; then
        options=$options awk '/^GPSD_OPTIONS=/ { print "GPSD_OPTIONS=\"" ENVIRON["options"] "\""; next } { print }' \
          /etc/default/gpsd > /etc/default/gpsd.navbridge && mv /etc/default/gpsd.navbridge /etc/default/gpsd
      else
        printf 'GPSD_OPTIONS="%s"\n' "$options" >> /etc/default/gpsd
      fi
    fi
  fi
fi
systemctl enable --now gpsd.socket
if $GNSS_TIME; then
  install -d -m 0755 /etc/chrony/conf.d
  install -m 0644 "$ROOT/packaging/$CHRONY_CONF" /etc/chrony/conf.d/navbridge-gnss.conf
  # Restarted for their new options; navbridge-core finds GPSD again within a
  # second.
  systemctl enable gpsd.service
  systemctl restart gpsd.service
  systemctl enable chrony.service
  systemctl restart chrony.service
  echo 'The clock follows the GNSS receiver once it has a fix: chronyc sources lists GPS.'
fi
echo 'Runtime dependencies and udev rules installed.'
