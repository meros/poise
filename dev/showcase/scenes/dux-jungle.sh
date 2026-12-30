# Material colours from Rousseau's jungle, by night, in Poise's overview.
. /show/lib.sh; . /show/dux/start.sh
READER_SIZE=18 TERM_ALPHA=.86 ICONS=Papirus-Dark
dux_start dark jungle.jpg << 'END'
{"currentThemeName": "dynamic", "blurEnabled": true, "popupTransparency": 0.8}
END
m "workspace number 2"; m "poise_engine master-stack"; editor sdf.rs 66; opened 1; files "Fight Between a Tiger and a Buffalo.jpg"; opened 2; term cava cava; opened 3
m "poise_layout master_ratio 58"
m "workspace number 3"; files "The Great Wave.jpg"; opened 4; player jungle; opened 5; m "resize set width 340 px"
m "workspace number 1"; reader jungle; opened 6; files "Twilight in the Wilderness.jpg"; opened 7; m splitv; m "layout tabbed"; editor sdf.rs 20; opened 8
key Escape; m '[title="Paintings" workspace="1"] focus'; park; sleep 6; m poise_overview; sleep 3; shot dux-jungle
