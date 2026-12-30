# Nord: columns that go past the edges, and a launcher that blurs what is behind it.
. /show/lib.sh; . /show/noctalia/start.sh
READER_SIZE=18 TERM_ALPHA=.78 ICONS=Papirus-Dark
noctalia_start Nord dark aurora.png << 'END'
[bar.main]
position = "top"
thickness = 36
margin_ends = 18
margin_edge = 14
background_opacity = 0.7
radius = 18
capsule = false
start = ["launcher", "workspaces", "media"]
center = ["clock"]
end = ["notifications", "volume", "nightlight", "control-center", "session"]
END
m "workspace number 2"; term notes sleep 999; opened 1; m "workspace number 1"; m "poise_engine scrolling"
files "The Great Wave.jpg"; opened 2; editor sdf.rs 66; opened 3; reader north; opened 4; player aurora; opened 5
m '[app_id="com.github.johnfactotum.Foliate"] resize set width 580 px'
m '[app_id="io.bassi.Amberol"] resize set width 340 px'
m '[title="sdf.rs"] focus'; key Escape; sleep 1; m '[app_id="io.bassi.Amberol"] focus'; m '[app_id="com.github.johnfactotum.Foliate"] focus'; park
sleep 5; shot noctalia-nord-bare
noctalia msg panel-toggle launcher; sleep 2; shot noctalia-nord; playerctl status; grep -i mpris ~/noctalia.log | tail -5
swaymsg -t get_tree -r | jq -c '.. | objects | select(.app_id?) | [.app_id, .name, .rect]'
