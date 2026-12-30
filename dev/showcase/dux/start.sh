# dux_start <light|dark> <wallpaper>, with settings.json on stdin.
# The Poise config, the template and the matugen config are those of docs/DUX_SHELL.md.
dux_start() {
    mkdir -p ~/.config/foot ~/.config/{dms,matugen,com.github.johnfactotum.Foliate/themes,helix/themes} ~/.local/state/dms
    touch ~/.config/foot/dank-colors.ini ~/.config/dms/.changelog-2.2
    TERM_THEME='~/.config/foot/dank-colors.ini' MODE=prefer-$1 HELIX_THEME=dux READER_THEME=shell.json desktop "Inter" "${MONO:-JetBrains Mono}" "${MONO_SIZE:-11}"
    echo '@import url("dank-colors.css");' | tee ~/.config/gtk-3.0/gtk.css > ~/.config/gtk-4.0/gtk.css
    python3 -I /show/guide.py /doc/DUX_SHELL.md matugen/poise.template > ~/.config/matugen/poise.template
    { python3 -I /show/guide.py /doc/DUX_SHELL.md matugen/config.toml; cat << 'END'
[templates.reader]
input_path = "/show/dux/reader.json"
output_path = "~/.config/com.github.johnfactotum.Foliate/themes/shell.json"
[templates.helix]
input_path = "/show/dux/helix.toml"
output_path = "~/.config/helix/themes/dux.toml"
END
    } > ~/.config/matugen/config.toml
    # No weather, for there is no network, and no meters of this computer
    jq '. + {fontFamily: "Inter", weatherEnabled: false, showWeather: false, showDock: true, soundsEnabled: false, barConfigs: [{id: "default", name: "Main Bar",
        enabled: true, position: 0, screenPreferences: ["all"], showOnLastDisplay: true, visible: true, spacing: 4, innerPadding: 2,
        leftWidgets: ["launcherButton", "workspaceSwitcher", "focusedWindow"], centerWidgets: ["music", "clock"],
        rightWidgets: ["clipboard", "notificationButton", "controlCenterButton"]}]}' > ~/.config/dms/settings.json
    jq -n --arg w "/assets/wall/$2" --argjson l "$([[ $1 == light ]] && echo true || echo false)" \
        '{isLightMode: $l, wallpaperPath: $w, nightModeEnabled: false, soundsEnabled: false}' > ~/.local/state/dms/session.json
    run "dms run >> ~/dms.log 2>&1"
    for _ in $(seq 400); do [[ -s ~/.config/poise/dux && -s ~/.config/foot/dank-colors.ini ]] && break; sleep .1; done
    sleep 2
}
