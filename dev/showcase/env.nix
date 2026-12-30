# The programs and fonts in the pictures, as one folder: bin/ and share/.
#   nix build --impure -f dev/showcase/env.nix -o <folder>/env
{ pkgs ? import (builtins.getFlake "github:NixOS/nixpkgs/nixos-unstable") { config = { }; } }:
pkgs.buildEnv {
  name = "poise-showcase";
  ignoreCollisions = true;
  pathsToLink = [ "/bin" "/share" "/lib/gio" "/lib/gdk-pixbuf-2.0" "/lib/gstreamer-1.0" "/etc/fonts" "/libexec" ];
  paths = with pkgs; [
    # the sandbox and the camera
    bubblewrap bash coreutils findutils gnugrep gnused gawk procps util-linux dbus jq python3
    grim wtype wlrctl wlr-randr wl-clipboard libnotify pipewire wireplumber playerctl
    imagemagick libwebp wf-recorder ffmpeg-headless sway-unwrapped glib gsettings-desktop-schemas
    # shells
    noctalia dms-shell quickshell matugen dgop waybar fuzzel mako swaybg
    # apps
    shared-mime-info fontconfig.bin
    foot kitty helix neovim-unwrapped yazi btop cava amberol foliate zathura chromium eza bat git
    # looks
    papirus-icon-theme adwaita-icon-theme hicolor-icon-theme adw-gtk3
    ubuntu-sans ubuntu-sans-mono inter jetbrains-mono ibm-plex material-symbols fira-code literata rubik nunito lexend
    geist-font maple-mono.NF nerd-fonts.jetbrains-mono nerd-fonts.symbols-only noto-fonts noto-fonts-cjk-serif noto-fonts-color-emoji
  ];
}
