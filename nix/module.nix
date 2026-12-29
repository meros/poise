# NixOS module: Poise as a session in the login screen, with what the session needs around it.
#
#   imports = [ poise.nixosModules.default ];
#   programs.poise.enable = true;
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.programs.poise;
  onlySession = config.services.displayManager.sessionPackages == [ cfg.package ];
in
{
  options.programs.poise = {
    enable = lib.mkEnableOption "Poise, a tiling Wayland compositor that reads sway's config";

    package = lib.mkOption {
      type = lib.types.package;
      defaultText = lib.literalExpression "the package of Poise's flake";
      description = "The Poise to install.";
    };

    extraPackages = lib.mkOption {
      type = lib.types.listOf lib.types.package;
      default = with pkgs; [
        brightnessctl
        foot
        fuzzel
        grim
        slurp
        swaylock
        wl-clipboard
      ];
      defaultText = lib.literalExpression ''
        with pkgs; [ brightnessctl foot fuzzel grim slurp swaylock wl-clipboard ]
      '';
      description = ''
        Programs for the session: a terminal, a launcher, a screen lock, screenshots, the clipboard
        and the brightness keys. Set your own list to use others.
      '';
    };

    extraConfig = lib.mkOption {
      type = lib.types.lines;
      default = "";
      example = ''
        bindsym Mod4+b exec firefox
      '';
      description = ''
        Settings in sway's syntax, for `/etc/poise/config.d/nixos.conf`. Poise reads them after its
        own for everybody who has no config yet. A config of one's own counts instead, unless it has
        the line `include /etc/poise/config.d/*.conf`, as the one from `poise --default-config` does.
      '';
    };

    portal.enable =
      lib.mkEnableOption "the desktop portals for screen sharing, screenshots, file choosers and global shortcuts"
      // {
        default = true;
      };
  };

  config = lib.mkIf cfg.enable {
    # It brings poise-portals.conf too, which is read for a session of Poise only.
    environment.systemPackages = [ cfg.package ] ++ cfg.extraPackages;
    environment.etc = lib.mkIf (cfg.extraConfig != "") {
      "poise/config.d/nixos.conf".text = cfg.extraConfig;
    };

    services.displayManager.sessionPackages = [ cfg.package ];
    # GDM starts "gnome" for somebody who never chose a session, and the login screen comes straight
    # back. It has a setting of its own for that. Beside another desktop the choice is not Poise's.
    services.displayManager.defaultSession = lib.mkIf onlySession (lib.mkOverride 1400 "poise");
    services.displayManager.gdm.settings = lib.mkIf onlySession {
      daemon.FallbackSession = lib.mkDefault "poise";
    };
    # poise-session.target, which starts graphical-session.target.
    systemd.packages = [ cfg.package ];

    # Fonts, the graphics driver, sound and the desktop's file types.
    services.graphical-desktop.enable = true;
    # Screen sharing needs PipeWire. With PulseAudio for the sound, PipeWire leaves that alone.
    services.pipewire = lib.mkIf config.services.pulseaudio.enable {
      alsa.enable = lib.mkOverride 900 false;
      pulse.enable = lib.mkOverride 900 false;
    };
    programs.dconf.enable = lib.mkDefault true;
    security.polkit.enable = true;
    # swaylock takes no password without a PAM service of its name.
    security.pam.services.swaylock = { };

    # The package says which portal does what (dist/poise-portals.conf). As a default: GNOME, Plasma
    # and others set this option as one too, and a plain value would throw theirs away.
    xdg.portal = lib.mkIf cfg.portal.enable {
      enable = true;
      configPackages = lib.mkDefault [ cfg.package ];
      extraPortals = [
        pkgs.xdg-desktop-portal-gtk
        # Global shortcuts.
        cfg.package
      ];
      wlr.enable = true;
      # Asks what to share. By its full path: the portal is a service, whose PATH has none of the
      # choosers that it looks for by itself, and then it shares a screen without asking. "dmenu"
      # offers windows too.
      wlr.settings.screencast = {
        chooser_type = lib.mkDefault "dmenu";
        chooser_cmd = lib.mkDefault "${lib.getExe pkgs.fuzzel} --dmenu --prompt='Share: '";
      };
    };
  };
}
