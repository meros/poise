# Kanagawa: windows that float over Hokusai's Great Wave, with Waybar.
. /show/lib.sh; . /show/waybar/start.sh
READER_SIZE=17 TERM_ALPHA=.94
waybar_start
m "workspace number 2"; player wave; opened 1; m "workspace number 1"
reader tea; opened 2; m splith
editor sdf.rs 66; opened 3; m splitv; m "layout tabbed"; files "The Great Wave.jpg"; opened 4
m '[app_id="com.github.johnfactotum.Foliate"] move right'; sleep .5
swaymsg -t get_tree -r | jq -c '.. | objects | select(.rect? and .layout?) | [.type, .layout, .app_id, .name, .rect]' | tail -6
m "focus parent"; m "floating enable, resize set 600 560, move absolute position 812 110"
term cava cava; opened 5; m "floating enable, resize set 420 150, move absolute position 28 632"
m '[app_id="com.github.johnfactotum.Foliate"] focus'
sleep 5; park; shot waybar-kanagawa
swaymsg -t get_tree -r | jq -c '.. | objects | select(.rect? and .layout?) | [.type, .layout, .app_id, .name, .rect]'; pgrep -a swaybg
