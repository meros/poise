# noctalia <builtin theme> <light|dark> <wallpaper>, with the bar's settings on stdin.
# The Poise config, the template and Noctalia's settings are those of docs/NOCTALIA.md.
noctalia_start() {
    mkdir -p ~/.config/noctalia ~/.config/com.github.johnfactotum.Foliate/themes
    CAVA_COLOR="theme = 'noctalia'" MODE=prefer-$2 HELIX_THEME=noctalia READER_THEME=shell.json desktop "Ubuntu Sans" "Ubuntu Sans Mono" "${MONO_SIZE:-12}"
    python3 -I /show/guide.py /doc/NOCTALIA.md poise.template > ~/.config/noctalia/poise.template
    {
        cat - << END
[shell]
offline_mode = true
telemetry_enabled = false
setup_wizard_enabled = false
font_family = "Ubuntu Sans"
[shell.panel]
transparency_mode = "glass"
[shell.launcher]
layout = "simple"
search_position = "top"
default_view = "all"
app_grid = true
width = 600
categories = false
[wallpaper]
enabled = true
transition = ["fade"]
[wallpaper.default]
path = "/assets/wall/$3"
[theme]
mode = "$2"
source = "builtin"
builtin = "$1"
[theme.templates]
enable_community_templates = false
builtin_ids = [${NOCTALIA_APPS:-"foot", "helix", "gtk3", "gtk4", "cava", "btop"}]
[theme.templates.user.poise]
input_path = "\$XDG_CONFIG_HOME/noctalia/poise.template"
output_path = "\$XDG_CONFIG_HOME/poise/noctalia"
post_hook = "swaymsg reload"
[theme.templates.user.reader]
input_path = "/show/noctalia/reader.json"
output_path = "\$XDG_CONFIG_HOME/com.github.johnfactotum.Foliate/themes/shell.json"
END
        cat
    } > ~/.config/noctalia/config.toml
    run "noctalia >> ~/noctalia.log 2>&1"
    for _ in $(seq 300); do [[ -s ~/.config/poise/noctalia && -s ~/.config/helix/themes/noctalia.toml ]] && noctalia msg status > /dev/null 2>&1 && break; sleep .1; done
    sleep 1; noctalia msg volume-set 60 > /dev/null
}
