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
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [ cfg.package ] ++ cfg.extraPackages;
    services.displayManager.sessionPackages = [ cfg.package ];
    # poise-session.target, which starts graphical-session.target.
    systemd.packages = [ cfg.package ];

    # Fonts, the graphics driver, sound and the desktop's file types.
    services.graphical-desktop.enable = true;
    programs.dconf.enable = lib.mkDefault true;
    security.polkit.enable = true;
    # swaylock takes no password without a PAM service of its name.
    security.pam.services.swaylock = { };

    # The package says which portal does what (dist/poise-portals.conf).
    xdg.portal = {
      enable = true;
      configPackages = [ cfg.package ];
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
