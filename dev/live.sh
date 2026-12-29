#!/usr/bin/env bash
# Temporary: this developer tool is dev/live/live.sh now. For timers and scripts that still name this path.
exec "$(dirname "${BASH_SOURCE[0]}")/live/live.sh" "$@"
