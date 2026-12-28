#!/bin/sh
# Installs Quack for the current user, in ~/.local. No root.
#
#   curl -fsSL https://raw.githubusercontent.com/pedronalis/quack-fm/main/install.sh | sh
#
# Options, after "| sh -s --" or to ./install.sh in a release or source folder:
#   --default       also open folders and "Show in folder" with Quack
#   --undo-default  give both back to the previous file manager
#   --uninstall     remove Quack; your settings stay
set -eu

REPO=https://github.com/pedronalis/quack-fm
RELEASE=quack-x86_64-linux
BUS=io.github.pedronalis.Quack
BIN=$HOME/.local/bin/quack
DATA=${XDG_DATA_HOME:-$HOME/.local/share}
CONFIG=${XDG_CONFIG_HOME:-$HOME/.config}
LAUNCHER=$DATA/applications/quack.desktop
ICON=$DATA/icons/hicolor/scalable/apps/quack.svg
SERVICES=$DATA/dbus-1/services
PICKER=org.freedesktop.impl.portal.desktop.quack.service
SHOW=org.freedesktop.FileManager1.service
PREVIOUS=$DATA/quack/previous-default.txt
FOLDERS="inode/directory x-directory/normal"

have() { command -v "$1" >/dev/null 2>&1; }
die() { printf '%s\n' "$@" >&2; exit 1; }

download() {
  if have curl; then curl -fsSL -o "$2" "$1"
  elif have wget; then wget -qO "$2" "$1"
  else die "Install curl or wget first."
  fi || die "Could not download $1"
}

# Sets FILES (holding packaging/) and PROGRAM: this folder's, or the latest release's.
find_files() {
  case $0 in
    *install.sh)
      FILES=$(cd "$(dirname "$0")" && pwd)
      if [ -d "$FILES/packaging" ]; then
        for PROGRAM in "$FILES/quack" "${CARGO_TARGET_DIR:-$FILES/target}/release/quack"; do
          [ ! -x "$PROGRAM" ] || return 0
        done
        die "Build it first: cargo build --release"
      fi ;;
  esac
  [ "$(uname -sm)" = "Linux x86_64" ] || die "The release is for Linux on x86-64. Build it from source: $REPO#build-from-source"
  mkdir -p "$HOME/.cache"
  temporary=$(mktemp -d "$HOME/.cache/quack-install.XXXXXX")
  trap 'rm -rf "$temporary"' EXIT
  trap 'exit 1' HUP INT TERM
  from=${QUACK_RELEASE_URL:-$REPO/releases/latest/download}
  echo "Downloading Quack"
  download "$from/$RELEASE.tar.gz" "$temporary/$RELEASE.tar.gz"
  download "$from/$RELEASE.tar.gz.sha256" "$temporary/$RELEASE.tar.gz.sha256"
  (cd "$temporary" && sha256sum -c "$RELEASE.tar.gz.sha256" >/dev/null) || die "The download does not match its checksum. Nothing was installed."
  tar -xzf "$temporary/$RELEASE.tar.gz" -C "$temporary"
  FILES=$temporary/$RELEASE
  PROGRAM=$FILES/quack
}

# Runs the program before touching anything: it only starts with its libraries in place.
check_program() {
  error=$("$PROGRAM" --version 2>&1 >/dev/null) && return
  case $error in
    *GLIBC_*) die "This system is older than the release supports (glibc 2.35 or newer)." "Build it from source: $REPO#build-from-source" ;;
    *libgst*) ;;
    *) die "${error:-Quack does not start on this computer.}" ;;
  esac
  if have apt-get; then how="sudo apt install libgstreamer-plugins-base1.0-0 gstreamer1.0-plugins-good gstreamer1.0-libav"
  elif have dnf; then how="sudo dnf install gstreamer1-plugins-base gstreamer1-plugins-good gstreamer1-plugins-bad-free gstreamer1-plugin-libav gstreamer1-plugin-openh264"
  elif have pacman; then how="sudo pacman -S --needed gst-plugins-base gst-plugins-good gst-libav"
  elif have zypper; then how="sudo zypper install gstreamer-plugins-base gstreamer-plugins-good gstreamer-plugins-bad gstreamer-plugins-libav"
  else die "Quack plays video and audio with GStreamer, which is missing. Install its base, good and libav plugins, then run this again."
  fi
  die "Quack plays video and audio with GStreamer, which is missing. Install it, then run this again:" "  $how"
}

# The packaged file $1 as $2, with this user's path to the program.
place() {
  mkdir -p "${2%/*}"
  sed "s|@QUACK_BIN@|$BIN|; s|^Exec=quack|Exec=$BIN|" "$FILES/packaging/$1" > "$2.new"
  mv -f "$2.new" "$2"
}

install_quack() {
  place quack.desktop "$LAUNCHER"
  # Declaring folders is enough to open them where no default was ever chosen.
  [ -e "$PREVIOUS" ] || forget_folders
  # install unlinks first: a Quack that is open keeps its own copy.
  install -D -m 755 "$PROGRAM" "$BIN"
  install -D -m 644 "$FILES/packaging/quack.svg" "$ICON"
  place "$BUS.service" "$SERVICES/$BUS.service"
}

forget_folders() { sed -i '/^MimeType=/d' "$LAUNCHER"; }

# The app that opens the folder type $1.
opens() { xdg-mime query default "$1" 2>/dev/null || :; }

# Keeps which app opens folders, for --undo-default. Before install_quack: with its
# launcher in place the answer may already be Quack.
remember_previous() {
  have xdg-mime || die "Making Quack the default needs xdg-mime (package xdg-utils)."
  mkdir -p "${PREVIOUS%/*}"
  for mime in $FOLDERS; do
    app=$(opens "$mime")
    case $app in
      "") ;;
      quack.desktop) [ ! -e "$PREVIOUS" ] || grep "^$mime " "$PREVIOUS" || : ;;
      *) echo "$mime $app" ;;
    esac
  done > "$PREVIOUS.new"
  mv -f "$PREVIOUS.new" "$PREVIOUS"
}

make_default() {
  # Someone's own choice for "Show in folder" waits beside the list.
  [ ! -e "$SERVICES/$SHOW" ] || grep -qF "$BIN" "$SERVICES/$SHOW" || mv "$SERVICES/$SHOW" "${PREVIOUS%/*}/previous-$SHOW"
  place "$SHOW" "$SERVICES/$SHOW"
  mkdir -p "$CONFIG" # Without it xdg-mime changes nothing and still says it did.
  for mime in $FOLDERS; do xdg-mime default quack.desktop "$mime"; done
}

undo_default() {
  [ -e "$PREVIOUS" ] || return 0
  rm -f "$SERVICES/$SHOW"
  [ ! -e "${PREVIOUS%/*}/previous-$SHOW" ] || mv "${PREVIOUS%/*}/previous-$SHOW" "$SERVICES/$SHOW"
  [ ! -e "$LAUNCHER" ] || forget_folders
  list=$CONFIG/mimeapps.list
  for mime in $FOLDERS; do
    [ "$(opens "$mime")" = quack.desktop ] || continue # Another app was chosen since.
    [ ! -e "$list" ] || sed -i --follow-symlinks -E "\\|^$mime=quack\\.desktop;?\$|d" "$list"
    app=$(sed -n "s|^$mime ||p" "$PREVIOUS")
    [ -z "$app" ] || xdg-mime default "$app" "$mime"
  done
  rm -f "$PREVIOUS"
}

# Neither command is everywhere, and the next login does the same.
refresh() {
  update-desktop-database -q "$DATA/applications" 2>/dev/null || :
  busctl --user call org.freedesktop.DBus / org.freedesktop.DBus ReloadConfig >/dev/null 2>&1 || :
}

main() {
  [ "$(id -u)" != 0 ] || die "Run it as your own user, without sudo: Quack goes in your home folder."
  case ${1:-} in
    ""|--default)
      [ ! -e "$BIN" ] || [ -e "$LAUNCHER" ] || die "$BIN is another program. Move it away first."
      find_files
      check_program
      [ -z "${1:-}" ] || remember_previous
      install_quack
      [ -z "${1:-}" ] || make_default
      refresh
      case :$PATH: in *":${BIN%/*}:"*) run=quack ;; *) run=$BIN ;; esac
      echo "$("$BIN" --version) is installed. Open it from the applications menu or with: $run" ;;
    --undo-default)
      undo_default
      refresh
      echo "Folders open with the previous file manager again." ;;
    --uninstall)
      [ -e "$LAUNCHER" ] || die "Quack is not installed for this user."
      [ ! -e "$SERVICES/$PICKER" ] || die "Quack still answers the Open and Save dialogs of other apps. Undo that first: $REPO#open-and-save-dialogs"
      undo_default
      rm -f "$BIN" "$LAUNCHER" "$ICON" "$SERVICES/$BUS.service"
      refresh
      echo "Quack is removed. Your settings are still in $CONFIG/quack and $DATA/quack." ;;
    *) die "Usage: install.sh [--default | --undo-default | --uninstall]" ;;
  esac
}

# Called on the last line, so a download cut halfway runs nothing.
main "$@"
