#!/usr/bin/env bash
# Temporary: this developer tool is dev/live/auto-live.sh now. For timers and scripts that still name this path.
exec "$(dirname "${BASH_SOURCE[0]}")/live/auto-live.sh" "$@"
