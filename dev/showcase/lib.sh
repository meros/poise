# Helpers for the scenes, read inside the sandbox. A scene starts a shell, opens apps, arranges them
# and takes a picture.
cd ~ || exit 1
mkdir -p ~/shots ~/.config/{poise,foot,helix,gtk-3.0,gtk-4.0} ~/.local/share

m() { swaymsg -- "$@" > /dev/null || echo "scene: Poise refused: $*"; }
run() { swaymsg -- "exec $*" > /dev/null; }
windows() { swaymsg -t get_tree -r | jq '[.. | objects | select(.pid? and .app_id?)] | length'; }
# opened <n>: waits until that many windows are there
opened() {
    for _ in $(seq 400); do [[ $(windows) -ge $1 ]] && { sleep .3; return; }; sleep .1; done
    echo "scene: only $(windows) of $1 windows"
}
shot() { grim ~/shots/"$1".png && echo "picture $1"; }
# The pointer out of the way, in the lower right corner
park() { m "seat - cursor set 1439 809"; }

# desktop <sans font> <mono font> <mono size>: the fonts and settings of the apps
desktop() {
    mkdir -p ~/.config/glib-2.0/settings
    cat > ~/.config/glib-2.0/settings/keyfile << END
[org/gnome/desktop/interface]
font-name='$1 11'
monospace-font-name='$2 11'
icon-theme='Papirus'
color-scheme='${MODE:-prefer-dark}'

[com/github/johnfactotum/Foliate]
color-scheme=$([[ "${MODE:-}" == prefer-light ]] && echo 1 || echo 4)

[com/github/johnfactotum/Foliate/viewer]
fold-sidebar=true

[com/github/johnfactotum/Foliate/viewer/view]
theme='${READER_THEME:-default}'
line-height=1.55
gap=${READER_GAP:-0.07}
max-column-count=uint32 ${READER_COLUMNS:-1}
animated=false

[com/github/johnfactotum/Foliate/viewer/font]
default-size=uint32 ${READER_SIZE:-18}
serif='Literata'

[io/bassi/Amberol]
enable-recoloring=${AMBEROL_RECOLOR:-false}
END
    printf '[Settings]\ngtk-icon-theme-name=%s\ngtk-font-name=%s 11\n' "${ICONS:-Papirus}" "$1" |
        tee ~/.config/gtk-3.0/settings.ini > ~/.config/gtk-4.0/settings.ini
    mkdir -p ~/.config/cava
    printf '[general]\nbar_width = 1\nbar_spacing = 1\nsensitivity = 180\n[smoothing]\nnoise_reduction = 70\n[color]\n%s\n' \
        "${CAVA_COLOR:-}" > ~/.config/cava/config
    # Apps with one entry each in the launchers
    mkdir -p ~/.local/share/applications
    for a in footclient foot-server org.quickshell org.pwmt.zathura-{cb,djvu,pdf-mupdf,ps} dms-open \
        dev.noctalia.Noctalia.Annotator dev.duxlabs.shell.notepad; do
        printf '[Desktop Entry]\nType=Application\nName=%s\nHidden=true\n' "$a" > ~/.local/share/applications/"$a".desktop
    done
    printf '%sfont=%s:size=%s\npad=18x14\n[csd]\npreferred=none\n[cursor]\nstyle=beam\nblink=no\n[colors-dark]\nalpha=%s\n[colors-light]\nalpha=%s\n' \
        "${TERM_THEME:+include=$TERM_THEME
}" "$2" "$3" "${TERM_ALPHA:-1}" "${TERM_ALPHA:-1}" > ~/.config/foot/foot.ini
    cat > ~/.config/helix/config.toml << END
theme = "${HELIX_THEME:-default}"
[editor]
line-number = "absolute"
cursorline = true
color-modes = true
bufferline = "never"
true-color = true
gutters = ["line-numbers", "spacer"]
[editor.statusline]
left = ["mode", "spacer", "file-name"]
center = []
right = ["position"]
[editor.lsp]
enable = false
END
}
reader() { run "foliate /assets/books/$1.epub"; }
# player <cover>: the music player with a cover drawn from that wallpaper. It gets the file once it is on
# the bus, or the bars never hear of the title. It then asks for attention, so it keeps the focus until it plays.
player() {
    run amberol; for _ in $(seq 50); do playerctl -l 2>&1 | grep -q Amberol && break; sleep .1; done
    run "amberol /assets/music/aria-$1.mp3"
    for _ in $(seq 80); do [[ $(playerctl status 2> /dev/null) == Playing ]] && break; sleep .1; done; sleep 1; }
# key <name>: press it in the window with the focus
key() { wtype -k "$1"; }
# place <criteria> <x> <y> <width> <height>: where a floating window goes
place() { m "[$1] floating enable, resize set $4 $5, move position $2 $3"; }
term() { local t=$1; shift; run "foot --title='$t' $*"; }
# files: the paintings in a file manager, with the picture beside the names
files() {
    mkdir -p ~/Paintings ~/.config/yazi
    cp /assets/pictures/twilight.jpg ~/Paintings/"Twilight in the Wilderness.jpg"
    cp /assets/pictures/wheat.jpg ~/Paintings/"Wheat Field with Cypresses.jpg"
    cp /assets/pictures/wave.jpg ~/Paintings/"The Great Wave.jpg"
    cp /assets/pictures/jungle.jpg ~/Paintings/"Fight Between a Tiger and a Buffalo.jpg"
    printf '[mgr]\nratio = [0, 3, 5]\n[preview]\nmax_width = 2400\nmax_height = 1600\n' > ~/.config/yazi/yazi.toml
    run "foot --title=Paintings --working-directory=/home/demo/Paintings yazi '/home/demo/Paintings/$1'"
}
editor() { mkdir -p ~/poise; cp "/assets/code/$1" ~/poise/; run "foot --title='$1' --working-directory=/home/demo/poise hx $1:$2"; }
