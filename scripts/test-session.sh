#!/usr/bin/env bash
# Own one private session and all its children. No desktop service activation.
# SESSION_SERVICES may point to a fixture directory for cold-activation tests.
set -uo pipefail
set +m
ROOT=$(cd "$(dirname "$0")/.." && pwd)
session_dir=$(mktemp -d /tmp/quack-bus-XXXXXX) || exit 1
session_pid=
cleanup() {
  if [[ -n "$session_pid" ]]; then
    kill -TERM -- "-$session_pid" 2>/dev/null || true
    for _ in {1..40}; do
      kill -0 -- "-$session_pid" 2>/dev/null || break
      sleep 0.05
    done
    # A run step may have left background children that ignore TERM.
    kill -KILL -- "-$session_pid" 2>/dev/null || true
    wait "$session_pid" 2>/dev/null || true
  fi
  rm -rf "$session_dir"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
mkdir -p "$session_dir/services"
# Use Python's XML escaping rather than interpolating arbitrary fixture paths.
python3 - "$ROOT/scripts/fixtures/session.conf" "$session_dir/session.conf" "${SESSION_SERVICES:-$session_dir/services}" <<'PY'
import pathlib
import sys
from xml.sax.saxutils import escape
template, destination, services = map(pathlib.Path, sys.argv[1:])
destination.write_text(template.read_text().replace('@SERVICEDIR@', escape(str(services.resolve()))))
PY
result=$?
[[ "$result" == 0 ]] || exit "$result"
setsid env -u DBUS_SESSION_BUS_ADDRESS -u DBUS_SESSION_BUS_PID \
  -u DBUS_STARTER_ADDRESS -u DBUS_STARTER_BUS_TYPE -u HYPRLAND_INSTANCE_SIGNATURE \
  dbus-run-session --config-file="$session_dir/session.conf" -- "$@" &
session_pid=$!
wait "$session_pid"
exit $?
