# The film: Rosé Pine, Gruvbox, Nord and back. Each time the theme first, and then the wallpaper.
. /show/lib.sh; . /show/noctalia/start.sh
# No GTK apps here: their colours take seconds on a computer without a settings daemon
NOCTALIA_APPS='"kitty", "helix", "cava"'
noctalia_start "Rosé Pine" light dawn.png << 'END'
[bar.main]
position = "top"
thickness = 36
margin_ends = 18
margin_edge = 14
background_opacity = 0.8
radius = 18
capsule = false
start = ["launcher", "workspaces", "media"]
center = ["clock"]
end = ["notifications", "volume", "nightlight", "control-center", "session"]
END
m "workspace number 3"; term notes sleep 999; opened 1; m "workspace number 2"; player dawn; opened 2
m "workspace number 1"
# kitty, for it takes new colours while it runs
printf 'include themes/noctalia.conf\nfont_family Ubuntu Sans Mono\nfont_size 11\nwindow_padding_width 10 14\nbackground_opacity 0.86\nhide_window_decorations yes\ncursor_blink_interval 0\nconfirm_os_window_close 0\nenable_audio_bell no\n' > ~/.config/kitty/kitty.conf
kitten_() { local t=$1; shift; run "kitty --title='$t' $*"; }
mkdir -p ~/poise; cp /assets/code/sdf.rs ~/poise/
# Noctalia looks for a program named hx, and the one of nixpkgs is a wrapper with another name
mkdir -p ~/bin; cp "$(dirname "$(readlink -f /bin/hx)")/.hx-wrapped" ~/bin/hx
hx="env $(grep -aom1 'HELIX_RUNTIME=/nix/store/[a-z0-9.-]*' "$(readlink -f /bin/hx)") /home/demo/bin/hx"
mkdir -p ~/Paintings ~/.config/yazi; cp /assets/pictures/twilight.jpg ~/Paintings/"Twilight in the Wilderness.jpg"
cp /assets/pictures/wheat.jpg ~/Paintings/"Wheat Field with Cypresses.jpg"; cp /assets/pictures/wave.jpg ~/Paintings/"The Great Wave.jpg"
printf '[mgr]\nratio = [0, 3, 5]\n' > ~/.config/yazi/yazi.toml
kitten_ sdf.rs --directory=/home/demo/poise $hx sdf.rs:66; opened 3
kitten_ README sleep 999; opened 4; m splitv; m "layout tabbed"
kitten_ Paintings --directory=/home/demo/Paintings bash -c '"sleep 2; exec yazi"'; opened 5
m "focus parent"; m splitv; kitten_ cava cava; opened 6
m "[title=cava] resize set height 200 px"; sleep 3; m "seat - cursor set 1599 899"; m "focus up"
theme() { noctalia msg theme-mode-set "$2" > /dev/null; noctalia msg color-scheme-set builtin "$1" > /dev/null; sleep .45; noctalia msg wallpaper-set "/assets/wall/$3" > /dev/null; }
sleep 1; shot film-1
if [[ -n "${FILM:-}" ]]; then
    wf-recorder -c libx264rgb -p preset=ultrafast -p crf=0 -r 60 -f /tmp/film.mkv > ~/record.log 2>&1 & r=$!
    sleep 2
fi
theme Gruvbox dark desert.png; sleep 2.6; [[ -z "${FILM:-}" ]] && shot film-2
theme Nord dark aurora.png; sleep 2.6; [[ -z "${FILM:-}" ]] && shot film-3
theme "Rosé Pine" light dawn.png; sleep 2.6; [[ -z "${FILM:-}" ]] && shot film-4
[[ -n "${FILM:-}" ]] && { kill -INT $r; wait $r; cp /tmp/film.mkv ~/shots/; }
