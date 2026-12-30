# waybar_start: the files of docs/WAYBAR.md in their places, with the Great Wave as the wallpaper.
waybar_start() {
    mkdir -p ~/.config/{waybar,fuzzel,mako} ~/Pictures ~/.config/com.github.johnfactotum.Foliate/themes
    CAVA_COLOR="$(printf "gradient = 1\ngradient_color_1 = '#2d4f67'\ngradient_color_2 = '#7e9cd8'\ngradient_color_3 = '#dcd7ba'")" MODE=prefer-dark HELIX_THEME=kanagawa READER_THEME=shell.json ICONS=Papirus-Dark TERM_THEME=/show/waybar/foot.ini \
        desktop Lexend "JetBrains Mono" "${MONO_SIZE:-11}"
    cp /show/waybar/reader.json ~/.config/com.github.johnfactotum.Foliate/themes/shell.json
    cp /assets/wall/wave.jpg ~/Pictures/great-wave.jpg
    printf '@define-color %s;\n' 'window_bg_color #1f1f28' 'window_fg_color #dcd7ba' 'view_bg_color #1f1f28' \
        'view_fg_color #dcd7ba' 'headerbar_bg_color #1f1f28' 'headerbar_fg_color #dcd7ba' 'accent_bg_color #7e9cd8' \
        'accent_color #7e9cd8' 'sidebar_bg_color #1a1a22' | tee ~/.config/gtk-3.0/gtk.css > ~/.config/gtk-4.0/gtk.css
    guide() { python3 -I /show/guide.py /doc/WAYBAR.md "$1"; }
    guide waybar/config.jsonc > ~/.config/waybar/config.jsonc
    guide waybar/style.css > ~/.config/waybar/style.css
    guide fuzzel/fuzzel.ini > ~/.config/fuzzel/fuzzel.ini
    guide mako/config > ~/.config/mako/config
    {
        printf 'output * mode 2880x1620 scale 2\ninput type:keyboard xkb_layout "us"\n'
        guide poise/config
    } > ~/.config/poise/config
    m reload; run swaybg -i ~/Pictures/great-wave.jpg -m fill; run mako; run waybar; sleep 3
}
