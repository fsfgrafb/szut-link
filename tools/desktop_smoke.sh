#!/usr/bin/env bash
# Execute in a fresh network namespace with an X display.
set -euo pipefail
cd "$1"
test "$(ip -o link show | wc -l)" = 1
ip link set lo up
export XDG_STATE_HOME=$(mktemp -d)
export XDG_CONFIG_HOME=$XDG_STATE_HOME
./szut-link-server -c /dev/null &
server=$!
trap 'kill "$server" 2>/dev/null || true' EXIT
sleep .3
./szut-link-gui --smoke --tun
if ip link show szut0 2>/dev/null; then exit 1; fi
