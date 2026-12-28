#!/usr/bin/env bash
# Copies what "Upscale" needs out of the Upscayl AppImage: the upscayl-bin
# program and two models (remacri-4x for pictures, upscayl-lite-4x for video).
#
#   scripts/setup-upscayl.sh [appimage]   # default: ~/AppImages/upscayl.appimage
#
# Lands in $XDG_DATA_HOME/quack/upscayl/{upscayl-bin,models/} (~45 MB). The
# AppImage is never run: its squashfs is read with unsquashfs, into a fresh
# temporary folder that goes away at the end.
set -euo pipefail

APPIMAGE=${1:-$HOME/AppImages/upscayl.appimage}
DEST=${XDG_DATA_HOME:-$HOME/.local/share}/quack/upscayl
MODELS=(remacri-4x upscayl-lite-4x)

[ -f "$APPIMAGE" ] || { echo "AppImage not found: $APPIMAGE" >&2; exit 1; }
command -v unsquashfs >/dev/null || { echo "unsquashfs is missing (package squashfs-tools)" >&2; exit 1; }

# The squashfs starts where the runtime's ELF ends: after its section headers.
le() { od -An -t"u$2" -j "$1" -N "$2" "$APPIMAGE" | tr -d ' '; }
[ "$(head -c 4 "$APPIMAGE" | od -An -tx1 | tr -d ' ')" = 7f454c46 ] || { echo "not an AppImage (ELF)" >&2; exit 1; }
OFFSET=$(( $(le 40 8) + $(le 58 2) * $(le 60 2) ))

WORK=$(mktemp -d /tmp/quack-upscayl-XXXXXX)
trap 'rm -rf "$WORK"' EXIT
WANT=(resources/bin/upscayl-bin)
for model in "${MODELS[@]}"; do
  WANT+=("resources/models/$model.param" "resources/models/$model.bin")
done
unsquashfs -q -n -o "$OFFSET" -d "$WORK/root" "$APPIMAGE" "${WANT[@]}" >/dev/null
for file in "${WANT[@]}"; do
  [ -s "$WORK/root/$file" ] || { echo "not in the AppImage: $file" >&2; exit 1; }
done

mkdir -p "$DEST/models"
install -m 755 "$WORK/root/resources/bin/upscayl-bin" "$DEST/upscayl-bin.new"
mv -f "$DEST/upscayl-bin.new" "$DEST/upscayl-bin"
for model in "${MODELS[@]}"; do
  for ext in param bin; do
    install -m 644 "$WORK/root/resources/models/$model.$ext" "$DEST/models/$model.$ext"
  done
done
echo "done: $DEST ($(du -sh "$DEST" | cut -f1))"
