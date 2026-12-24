#!/usr/bin/env bash
# Load this version's default configuration files into an installed NavBridge.
# An update keeps the files already there, and a newer app can stop at a key or
# a value it no longer has. The files replaced are kept in /var/backups/navbridge.
set -euo pipefail

ROOT=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
CONFIG_DIR=/opt/navbridge/config
STATE_DIR=/var/lib/navbridge
DRY_RUN=0
FILES=()
ARGS=("$@")
for arg in "$@"; do
  case "${arg%.toml}" in
    core|frontend|keyboard|settings) FILES+=("${arg%.toml}") ;;
    --dry-run) DRY_RUN=1 ;;
    --help|-h)
      echo "Usage: $0 [--dry-run] [core] [frontend] [keyboard] [settings]"
      echo "Replace the installed configuration files with this version's defaults: those named, or all four."
      echo "settings holds the choices made in the menu, such as the screen layout and the preferred phone;"
      echo "  to keep them, name the other three."
      echo "The files replaced are kept in /var/backups/navbridge. Nothing is restarted."
      echo "--dry-run: show what would change."
      exit 0 ;;
    *) echo "Unknown option: $arg" >&2; exit 2 ;;
  esac
done
(( ${#FILES[@]} )) || FILES=(core frontend keyboard settings)

# The settings are readable by NavBridge's account alone.
if [[ $EUID != 0 ]]; then exec sudo -- "$0" "${ARGS[@]}"; fi
if [[ ! -d $CONFIG_DIR || ! -d $STATE_DIR ]]; then
  echo "NavBridge is not installed here; scripts/install_systemd.sh installs it with the defaults." >&2
  exit 1
fi
for file in "${FILES[@]}"; do
  [[ -f $ROOT/config/$file.toml ]] || { echo "Missing $ROOT/config/$file.toml" >&2; exit 1; }
done

# A file's settings without its comments, each after its [table], and sorted: a
# setting that only moved is the same.
values() {
  tr -d '\r' < "$1" | awk '/^[ \t]*(#|$)/ { next } /^[ \t]*\[/ { table = $0 " "; next } { print table $0 }' | LC_ALL=C sort
}

wireless() {
  [[ -f $1 ]] && grep -Eq '^[[:space:]]*wireless_android_auto[[:space:]]*=[[:space:]]*true' "$1"
}

BACKUP="/var/backups/navbridge/$(date +%Y%m%d-%H%M%S)-$$-config"
CHANGED=0
HOTSPOT=0
SETTINGS=0
for file in "${FILES[@]}"; do
  default="$ROOT/config/$file.toml"
  installed="$CONFIG_DIR/$file.toml"
  access=(-m 0644)
  if [[ $file == settings ]]; then
    installed="$STATE_DIR/$file.toml"
    # The core writes this one: it belongs to NavBridge's account, as its directory does.
    access=(-o "$(stat -c %U "$STATE_DIR")" -g "$(stat -c %G "$STATE_DIR")" -m 0640)
  fi
  if [[ -f $installed ]]; then
    if cmp -s "$default" "$installed"; then
      echo "$installed: already the default"
      continue
    fi
    echo "$installed (-: installed, +: default):"
    if diff --unchanged-line-format= --old-line-format='  - %L' --new-line-format='  + %L' \
      <(values "$installed") <(values "$default"); then
      echo "  the same settings; only the comments or their order differ"
    fi
  else
    echo "$installed: missing"
  fi
  CHANGED=1
  if [[ $file == settings ]]; then
    SETTINGS=1
    if wireless "$default" && ! wireless "$installed"; then HOTSPOT=1; fi
  fi
  (( ! DRY_RUN )) || continue
  if [[ -f $installed ]]; then
    install -d -m 0700 "$BACKUP"
    cp -a "$installed" "$BACKUP/"
  fi
  # Renamed into place, so that a power cut leaves the old file or the new one.
  install "${access[@]}" "$default" "$installed.new"
  mv -f "$installed.new" "$installed"
done

if (( ! CHANGED )); then
  echo "Nothing to do."
  exit 0
fi
echo
if (( HOTSPOT )); then
  echo "Wireless mode is on by default: once NavBridge restarts, the Pi's Wi-Fi becomes the hotspot (10.42.0.1)"
  echo "and leaves the home network. To stay on it, set wireless_android_auto = false in $STATE_DIR/settings.toml first."
fi
if (( DRY_RUN )); then
  echo "Dry run: nothing was changed."
  exit 0
fi
if [[ -d $BACKUP ]]; then echo "The previous files are in $BACKUP"; fi
# New files for an app that is not there yet: the old one may not take them.
for built in "$ROOT/bin/navbridge-core" "$ROOT/target/release/navbridge-core"; do
  [[ -f $built ]] || continue
  if ! cmp -s "$built" /opt/navbridge/bin/navbridge-core; then
    echo "The installed NavBridge is not this version: run $ROOT/scripts/install_systemd.sh before it restarts."
  fi
  break
done
echo "The defaults apply once NavBridge restarts: sudo systemctl restart navbridge-core navbridge-ui"
if (( SETTINGS )); then
  echo "Restart it before using the menu, which would write the old settings back."
fi
