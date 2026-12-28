#!/usr/bin/env bash
# Headless UI test. Runs Quack on a virtual X server (Xvfb), optionally sends keys
# with xdotool, captures the window with ImageMagick. Nothing appears on the live
# session and no Hyprland workspace is touched.
#
#   scripts/ui-test.sh [path-or-URI ...]
#   KEYS="Down Down Right" scripts/ui-test.sh /tmp
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
# Re-enter the whole harness under dbus-run-session so run: and Quack share it.
if [[ "${QUACK_UI_PRIVATE_BUS:-}" != 1 ]]; then
  exec "$ROOT/scripts/test-session.sh" env QUACK_UI_PRIVATE_BUS=1 bash "$0" "$@"
fi
unset QUACK_UI_PRIVATE_BUS HYPRLAND_INSTANCE_SIGNATURE WAYLAND_DISPLAY WAYLAND_SOCKET SWAYSOCK
source "$ROOT/scripts/listing-ready.sh"
BIN=${BIN:-${CARGO_TARGET_DIR:-$ROOT/target}/debug/quack}
DIR=${1:-$ROOT}
ARGS=("$@")
if [ "${#ARGS[@]}" -eq 0 ]; then ARGS=("$ROOT"); fi
OUT=${OUT:-/tmp/quack-ui.png}
# A display nobody holds: another session's harness may be running beside this one.
if [ -z "${DISP:-}" ]; then
  n=$((70 + RANDOM % 20))
  while [ -e "/tmp/.X${n}-lock" ] || [ -e "/tmp/.X11-unix/X${n}" ]; do n=$((n + 1)); done
  DISP=":$n"
fi
if [[ -e "/tmp/.X${DISP#:}-lock" || -e "/tmp/.X11-unix/X${DISP#:}" ]]; then
  echo "FAIL: display $DISP is already in use"
  exit 1
fi
SIZE=${SIZE:-1120x720}
KEYS=${KEYS:-}
# Semicolon-separated scripted input: key:Down, key:ctrl+t, type:abc, sleep:0.6, click:300:152,
# cclick:300:152 (Ctrl held), dclick:300:152 (double click), move:300:152, press:300:152 / release (drag with move: between),
# mark:label, listing-ready:/absolute/path (requires QUACK_DEBUG_LISTING=1),
# run:command (same private bus/display/XDG as Quack; no semicolons in command),
# STEP_DELAY sets the interval between actions; APP_LOG preserves worker logs.
# hold:ctrl / unhold:ctrl, mclick:300:152 (wheel button), back / fwd (mouse buttons 8 and 9),
# cwheel:3 (Ctrl+wheel, positive grows, negative shrinks), wheelup:3 (wheel away from you)
STEPS=${STEPS:-}
# Comma-separated "x:y" points clicked before the screenshot.
CLICKS=${CLICKS:-}
WAIT=${WAIT:-3}

APP_PID=""
XVFB_PID=""
DISPLAY_NUM=${DISP#:}
cleanup() {
  if [ -n "$APP_PID" ]; then
    kill -9 "$APP_PID" 2>/dev/null || true
    wait "$APP_PID" 2>/dev/null || true
  fi
  # Preserve the receipt on timeouts too, before removing our sandbox.
  if [[ -n "${APP_LOG:-}" && -n "${SANDBOX:-}" && -f "$SANDBOX/app.log" ]]; then cp "$SANDBOX/app.log" "$APP_LOG"; fi
  if [ -n "$APP_PID" ]; then
    rm -f "${QUACK_DEBUG_OUTPUT_DIR:-/tmp}/quack-media-$APP_PID.txt" "${QUACK_DEBUG_OUTPUT_DIR:-/tmp}/quack-media-frame-$APP_PID.txt" || true
  fi
  if [ -n "$XVFB_PID" ]; then
    kill "$XVFB_PID" 2>/dev/null || true
    wait "$XVFB_PID" 2>/dev/null || true
  fi
  # /tmp is RAM: a sandbox this script made goes with it (KEEP_SANDBOX=1 to inspect it).
  [ -n "$OWN_SANDBOX" ] && [ -z "${KEEP_SANDBOX:-}" ] && rm -rf "$SANDBOX"
  return 0
}
trap cleanup EXIT

rm -f "$OUT"

# Isolated XDG dirs: tests never touch the real config, journal or trash.
OWN_SANDBOX=""
if [ -z "${SANDBOX:-}" ]; then
  SANDBOX=$(mktemp -d /tmp/quack-sandbox-XXXXXX)
  OWN_SANDBOX=1
fi
mkdir -p "$SANDBOX/config" "$SANDBOX/data" "$SANDBOX/cache"
# Keep the global index cheap during tests: only index the directory under test
# (INDEX_ROOTS points it elsewhere, e.g. somewhere big enough to watch it build).
mkdir -p "$SANDBOX/config/quack"
printf 'index_roots = [%s]\n' "$(python3 -c 'import json, sys; print(json.dumps(sys.argv[1]))' "${INDEX_ROOTS:-$DIR}")" > "$SANDBOX/config/quack/config.toml"
if [ -n "${DARK:-}" ]; then
  printf 'dark = %s\n' "$DARK" >> "$SANDBOX/config/quack/config.toml"
fi
# Captures are of still screens: motion is off unless MOTION=1 (or CONFIG
# sets it itself; a key twice would break the file).
if [ "${MOTION:-0}" != 1 ] && [[ "${CONFIG:-}" != *reduce_motion* ]]; then
  printf 'reduce_motion = true\n' >> "$SANDBOX/config/quack/config.toml"
fi
# CONFIG="text_scale = 150;density = \"Compact\"" adds config lines, split on ';'.
if [ -n "${CONFIG:-}" ]; then
  printf '%s\n' "$CONFIG" | tr ';' '\n' >> "$SANDBOX/config/quack/config.toml"
fi
if [ -f "$HOME/.config/user-dirs.dirs" ]; then
  cp "$HOME/.config/user-dirs.dirs" "$SANDBOX/config/user-dirs.dirs"
fi
echo "sandbox=$SANDBOX"
export QUACK_DEBUG_OUTPUT_DIR="${QUACK_DEBUG_OUTPUT_DIR:-$SANDBOX}"

Xvfb "$DISP" -screen 0 "${SIZE}x24" -nolisten tcp >"$SANDBOX/xvfb.log" 2>&1 &
XVFB_PID=$!
ready=0
for _ in $(seq 1 80); do
  kill -0 "$XVFB_PID" 2>/dev/null || break
  if [ -S "/tmp/.X11-unix/X${DISPLAY_NUM}" ]; then
    ready=1
    break
  fi
  sleep 0.1
done
sleep 0.5
if [ "$ready" -eq 0 ] || ! kill -0 "$XVFB_PID" 2>/dev/null; then
  echo "FAIL: Xvfb did not come up on $DISP"
  tail -5 "$SANDBOX/xvfb.log"
  exit 1
fi

# GL through Mesa's llvmpipe: the shots never depend on the NVIDIA card (its
# Vulkan device is lost when other programs fill the video memory).
# Software GL only: glvnd would otherwise hand EGL to the NVIDIA driver, which
# ties the harness to the real GPU (and segfaults when that GPU needs a reset).
# Forced, not defaulted: the desktop session exports __GLX_VENDOR_LIBRARY_NAME=nvidia.
export DISPLAY="$DISP" QUACK_DEBUG_VIEWPORT=1 WGPU_BACKEND="${WGPU_BACKEND:-gl}"
export __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json
export __GLX_VENDOR_LIBRARY_NAME=mesa LIBGL_ALWAYS_SOFTWARE=1
export XDG_CONFIG_HOME="$SANDBOX/config" XDG_DATA_HOME="$SANDBOX/data"
export XDG_CACHE_HOME="$SANDBOX/cache"
# GVfs and runtime sockets are private too; never enumerate live network mounts.
mkdir -p "$SANDBOX/runtime"
chmod 700 "$SANDBOX/runtime"
export XDG_RUNTIME_DIR="$SANDBOX/runtime"
# An empty cache makes GStreamer scan every plugin (10 s here) before the first
# video, folder or PDF preview; the plugin list is shared between runs instead.
export GST_REGISTRY="${GST_REGISTRY:-${TMPDIR:-/tmp}/quack-test-gst-registry.bin}"
"$BIN" "${ARGS[@]}" >"$SANDBOX/app.log" 2>&1 &
APP_PID=$!

# Poll for crash during WAIT seconds; break early on quack-debug.txt only when STEPS runs.
poll_steps=$(awk -v w="$WAIT" 'BEGIN { n = int(w * 10 + 0.999999); print (n < 1 ? 1 : n) }')
for _ in $(seq 1 "$poll_steps"); do
  kill -0 "$APP_PID" 2>/dev/null || break
  if [ -n "$STEPS" ] && [ -s "$QUACK_DEBUG_OUTPUT_DIR/quack-debug.txt" ]; then
    sleep 0.5
    break
  fi
  sleep 0.1
done

if ! kill -0 "$APP_PID" 2>/dev/null; then
  echo "FAIL: app exited before capture"
  tail -20 "$SANDBOX/app.log"
  exit 1
fi

if [ -n "$KEYS" ]; then
  wid=$(DISPLAY="$DISP" xdotool search --name "${WINDOW_NAME:-Quack}" 2>/dev/null | head -1 || true)
  if [ -n "${wid:-}" ]; then
    DISPLAY="$DISP" xdotool windowfocus "$wid" 2>/dev/null
    sleep 0.2
    # shellcheck disable=SC2086
    DISPLAY="$DISP" xdotool key --clearmodifiers $KEYS
    sleep 0.8
  else
    echo "warn: window not found for scripted keys"
  fi
fi

frame_stats() {
  local snapshot
  for _ in {1..100}; do
    snapshot=$(cat "$QUACK_DEBUG_OUTPUT_DIR/quack-frames.txt" 2>/dev/null)
    if [[ "$snapshot" == frames=* && "$snapshot" == *first_frames_max_ms=* ]]; then
      printf '%s\n' "$snapshot"
      return 0
    fi
    sleep 0.01
  done
  echo 'FAIL: frame statistics unavailable' >&2
  return 1
}

win_focus() {
  wid=$(DISPLAY="$DISP" xdotool search --name "${WINDOW_NAME:-Quack}" 2>/dev/null | head -1 || true)
  if [ -n "${wid:-}" ]; then
    DISPLAY="$DISP" xdotool windowfocus "$wid" 2>/dev/null
    sleep 0.15
    return 0
  fi
  return 1
}

if [ -n "$STEPS" ]; then
  if win_focus; then
    IFS=';' read -ra steps <<< "$STEPS"
    for step in "${steps[@]}"; do
      kind=${step%%:*}
      value=${step#*:}
      case "$kind" in
        run)
          if ! bash -o pipefail -c "$value"; then
            echo "FAIL: run step: $value"
            exit 1
          fi
          ;;
        key)   DISPLAY="$DISP" xdotool key --clearmodifiers "$value" ;;
        mark) echo "mark=$value at_us=$(date +%s%6N)"; continue ;;
        listing-ready)
          offset=$(wc -c < "$SANDBOX/app.log")
          ready=0
          for _ in {1..1200}; do
            if listing_ready "$SANDBOX/app.log" "$offset" "$value"; then ready=1; break; fi
            sleep 0.1
          done
          [[ "$ready" == 1 ]] || { echo 'FAIL: listing timeout'; exit 1; }
          ;;
        type)  DISPLAY="$DISP" xdotool type --delay 15 "$value" ;;
        sleep) sleep "$value" ;;
        click) x=${value%%:*}; y=${value##*:}; DISPLAY="$DISP" xdotool mousemove "$x" "$y" click 1 ;;
        dclick) x=${value%%:*}; y=${value##*:}; DISPLAY="$DISP" xdotool mousemove "$x" "$y" click --repeat 2 --delay 80 1 ;;
        rclick) x=${value%%:*}; y=${value##*:}; DISPLAY="$DISP" xdotool mousemove "$x" "$y" click 3 ;;
        cclick) x=${value%%:*}; y=${value##*:}; DISPLAY="$DISP" xdotool mousemove "$x" "$y" keydown ctrl click 1 keyup ctrl ;;
        move)  x=${value%%:*}; y=${value##*:}; DISPLAY="$DISP" xdotool mousemove "$x" "$y" ;;
        wheel) DISPLAY="$DISP" xdotool click --repeat "$value" --delay 16 5 ;;
        wheelup) DISPLAY="$DISP" xdotool click --repeat "$value" --delay 16 4 ;;
        scroll) DISPLAY="$DISP" xdotool click --repeat "$value" --delay 8 5 ;;
        stats)
          echo "sample=$value threads=$(find "/proc/$APP_PID/task" -mindepth 1 -maxdepth 1 | wc -l)"
          frame_stats || exit 1
          ps -T -p "$APP_PID" -o comm= | sort | uniq -c
          ;;
        media-ready)
          ready=0
          for _ in {1..200}; do
            if [[ $(cat "$QUACK_DEBUG_OUTPUT_DIR/quack-media-$APP_PID.txt" 2>/dev/null || true) == 'playing ok' ]]; then ready=1; break; fi
            sleep 0.1
          done
          [[ "$ready" == 1 ]] || { echo 'FAIL: media startup timeout'; exit 1; }
          sleep 0.5
          ;;
        frame-ready)
          ready=0
          for _ in {1..250}; do
            if [[ -s "$QUACK_DEBUG_OUTPUT_DIR/quack-media-frame-$APP_PID.txt" ]]; then ready=1; break; fi
            sleep 0.1
          done
          [[ "$ready" == 1 ]] || { echo 'FAIL: decoded frame timeout'; exit 1; }
          sleep 0.5
          ;;
        measure)
          label=${value%%:*}; seconds=${value#*:}
          before=$(frame_stats | sed -n 's/^frames=\([0-9]*\).*/\1/p')
          sleep "$seconds"
          after=$(frame_stats | sed -n 's/^frames=\([0-9]*\).*/\1/p')
          [[ "$before" =~ ^[0-9]+$ && "$after" =~ ^[0-9]+$ ]] || exit 1
          echo "sample=$label idle_seconds=$seconds idle_frames=$((after-before))"
          ;;
        mclick) x=${value%%:*}; y=${value##*:}; DISPLAY="$DISP" xdotool mousemove "$x" "$y" click 2 ;;
        back)  DISPLAY="$DISP" xdotool click 8 ;;
        fwd)   DISPLAY="$DISP" xdotool click 9 ;;
        cwheel)
          if [ "$value" -lt 0 ]; then button=5; value=$((-value)); else button=4; fi
          DISPLAY="$DISP" xdotool keydown ctrl click --repeat "$value" --delay 40 "$button" keyup ctrl ;;
        press) x=${value%%:*}; y=${value##*:}; DISPLAY="$DISP" xdotool mousemove "$x" "$y" mousedown 1 ;;
        release) DISPLAY="$DISP" xdotool mouseup 1 ;;
        hold)  DISPLAY="$DISP" xdotool keydown "$value" ;;
        unhold) DISPLAY="$DISP" xdotool keyup "$value" ;;
        *) echo "FAIL: unknown step kind: $kind"; exit 1 ;;
      esac
      sleep "${STEP_DELAY:-0.35}"
    done
    sleep 0.4
  else
    echo "FAIL: no window for scripted steps"
    exit 1
  fi
fi

if [ -n "$CLICKS" ]; then
  IFS=',' read -ra points <<< "$CLICKS"
  for point in "${points[@]}"; do
    x=${point%%:*}
    y=${point##*:}
    DISPLAY="$DISP" xdotool mousemove "$x" "$y" click 1
    sleep 0.5
  done
  sleep 0.5
fi

if DISPLAY="$DISP" import -window root "$OUT" 2>/dev/null; then
  echo "shot=$OUT"
else
  echo "FAIL: could not capture"
  exit 1
fi

if [ -s "$QUACK_DEBUG_OUTPUT_DIR/quack-debug.txt" ]; then
  sed 's/^/viewport: /' "$QUACK_DEBUG_OUTPUT_DIR/quack-debug.txt"
fi

if [ -s "$SANDBOX/app.log" ]; then
  echo "--- app log"
  tail -12 "$SANDBOX/app.log"
fi

# Optional lifecycle check: close through the app after capturing, then let its
# index worker flush and record a clean shutdown before sandbox cleanup.
if [ "${CLOSE:-0}" = 1 ]; then
  if win_focus; then
    DISPLAY="$DISP" xdotool key --clearmodifiers ctrl+q
  fi
  for _ in {1..300}; do
    kill -0 "$APP_PID" 2>/dev/null || break
    sleep 0.1
  done
  if kill -0 "$APP_PID" 2>/dev/null; then
    echo 'FAIL: app did not close cleanly'
    exit 1
  fi
  if ! wait "$APP_PID"; then
    echo 'FAIL: app returned an error while closing'
    exit 1
  fi
  APP_PID=""
  echo 'closed=clean'
fi
