# Material colours from Van Gogh's wheat field, by day: a letter he wrote that year, and code beside it.
. /show/lib.sh; . /show/dux/start.sh
READER_SIZE=18 TERM_ALPHA=.86
dux_start light wheat.jpg << 'END'
{"currentThemeName": "dynamic", "blurEnabled": true, "popupTransparency": 0.8}
END
m "workspace number 2"; player wheat; opened 1; m "workspace number 1"
reader letters; opened 2; files "Wheat Field with Cypresses.jpg"; opened 3; m splitv; m "layout tabbed"; editor sdf.rs 66; opened 4
key Escape; park; sleep 3; shot dux-wheat-bare
dms ipc call dash open media; sleep 3; shot dux-wheat
