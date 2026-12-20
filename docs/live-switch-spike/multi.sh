#!/usr/bin/env bash
alacritty & gnome-calculator & 
google-chrome-stable --user-data-dir="$XDG_RUNTIME_DIR/chrome" --no-first-run --no-default-browser-check --ozone-platform=wayland 'data:text/html,<title>spike</title><h1>clock</h1><p id=t></p><input autofocus><script>setInterval(()=>t.textContent=performance.now()|0,100)</script>' &
wait
