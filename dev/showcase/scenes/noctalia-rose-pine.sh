# Rosé Pine Dawn: a light desk for reading. A book, a tab group and music.
. /show/lib.sh; . /show/noctalia/start.sh
READER_SIZE=19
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
reader sierra; opened 3
editor sdf.rs 66; opened 4; m splitv; m "layout tabbed"; key Escape
m "focus parent"; term cava cava; opened 5; m "move down"; m "resize set height 24 ppt"
m '[app_id="com.github.johnfactotum.Foliate"] resize set width 44 ppt'
m '[title="sdf.rs"] focus'; sleep 1; files "Twilight in the Wilderness.jpg"; opened 6
park; sleep 4; shot noctalia-rose-pine
