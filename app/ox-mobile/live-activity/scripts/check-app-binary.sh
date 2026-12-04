#!/bin/sh
# Test-only check that an app binary links the opt-in Live Activity bridge.
#
# Usage: check-app-binary.sh OPT_IN_BINARY [STANDARD_BINARY]
#
# The opt-in simulator app must define every C shim entry point. The default app
# must define none of them. This reads symbols with nm; it does not launch the
# app or run ActivityKit.
set -eu

usage() {
  echo "usage: $0 OPT_IN_BINARY [STANDARD_BINARY]" >&2
  exit 2
}

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
  usage
fi

nm_bin="${NM:-nm}"
opt_in_symbols="$("$nm_bin" -g "$1")"

defined_symbol() {
  printf '%s\n' "$1" | awk -v symbol="$2" '
    {
      name = $NF
      sub(/^_/, "", name)
      if (name == symbol && $(NF - 1) ~ /^[TtWwDdBb]$/) {
        found = 1
      }
    }
    END { exit found ? 0 : 1 }
  '
}

symbols="ox_live_activity_start ox_live_activity_update ox_live_activity_remote_show ox_live_activity_copy_push_token ox_live_activity_end"

for symbol in $symbols; do
  if ! defined_symbol "$opt_in_symbols" "$symbol"; then
    echo "missing defined symbol $symbol in $1" >&2
    exit 1
  fi
done

if [ "$#" -eq 2 ]; then
  standard_symbols="$("$nm_bin" -g "$2")"
  for symbol in $symbols; do
    if defined_symbol "$standard_symbols" "$symbol"; then
      echo "standard app unexpectedly defines $symbol: $2" >&2
      exit 1
    fi
  done
fi

echo "Live Activity bridge symbols are linked only into the opt-in app binary"
