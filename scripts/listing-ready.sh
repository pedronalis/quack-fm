#!/usr/bin/env bash
listing_ready() {
  local log=$1 offset=$2 dir=$3
  # The key may have completed before the harness starts waiting. Only the
  # latest applied directory can satisfy this initial snapshot.
  if QUACK_LISTING_TARGET="$dir" awk '
    /^listing state=applied / {
      marker = index($0, " dir=")
      if (marker) latest = substr($0, marker + 5)
    }
    END { exit !(latest == ENVIRON["QUACK_LISTING_TARGET"]) }
  ' "$log"; then
    return 0
  fi
  listing_applied_since "$log" "$offset" "$dir"
}

# Match complete applied-listing records appended after a byte offset.
listing_applied_since() {
  local log=$1 offset=$2 dir=$3
  tail -c "+$((offset + 1))" "$log" 2>/dev/null |
    QUACK_LISTING_TARGET="$dir" awk '
      /^listing state=applied / {
        marker = index($0, " dir=")
        if (marker && substr($0, marker + 5) == ENVIRON["QUACK_LISTING_TARGET"]) found = 1
      }
      END { exit !found }
    '
}
