# Gruvbox: a warm, dark desk for work. Master-stack, and the bar down the left side.
. /show/lib.sh; . /show/noctalia/start.sh
READER_SIZE=17 TERM_ALPHA=.86 ICONS=Papirus-Dark
noctalia_start Gruvbox dark desert.png << 'END'
[bar.main]
position = "left"
thickness = 44
margin_ends = 12
margin_edge = 12
background_opacity = 0.8
radius = 17
capsule = false
start = ["launcher", "workspaces"]
center = ["clock"]
end = ["notifications", "volume", "nightlight", "control-center", "session"]
END
m "workspace number 2"; player desert; opened 1; m "workspace number 1"; m "poise_engine master-stack"
editor sdf.rs 66; opened 2; reader rain; opened 3
files "Wheat Field with Cypresses.jpg"; opened 4
m '[title="sdf.rs"] focus'; m "poise_layout master_ratio 56"
key Escape; park; sleep 6; shot noctalia-gruvbox
swaymsg -t get_tree -r | jq -c '.. | objects | select(.rect? and .layout?) | [.type, .layout, .app_id, .name, .rect]'
