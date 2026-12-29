# The NixOS module beside other desktops and settings: every system evaluates, and the other desktop
# keeps what it has without Poise. Builds nothing.
{
  nixpkgs,
  system,
  module,
  overlay,
  # The flake's own package.
  poise,
}:
let
  inherit (nixpkgs) lib;

  systemOf =
    modules:
    (nixpkgs.lib.nixosSystem {
      inherit system;
      modules = modules ++ [
        {
          boot.loader.grub.enable = false;
          fileSystems."/" = {
            device = "none";
            fsType = "tmpfs";
          };
          users.users.alice.isNormalUser = true;
          system.stateVersion = "25.11";
        }
      ];
    }).config;
  withPoise = {
    imports = [ module ];
    programs.poise.enable = true;
  };

  # Forces the whole system, with its assertions.
  evaluates = c: builtins.seq c.system.build.toplevel.drvPath true;
  portals = c: map (p: p.name) c.xdg.portal.configPackages;
  sessions = c: c.services.displayManager.sessionData.sessionNames;

  others = {
    gnome = {
      services.desktopManager.gnome.enable = true;
      services.displayManager.gdm.enable = true;
    };
    plasma = {
      services.desktopManager.plasma6.enable = true;
      services.displayManager.sddm.enable = true;
    };
    cosmic = {
      services.desktopManager.cosmic.enable = true;
      services.displayManager.cosmic-greeter.enable = true;
    };
    sway = {
      programs.sway.enable = true;
      services.displayManager.gdm.enable = true;
    };
    hyprland = {
      programs.hyprland.enable = true;
      services.displayManager.gdm.enable = true;
    };
    niri = {
      programs.niri.enable = true;
      services.displayManager.gdm.enable = true;
    };
  };

  beside =
    name: other:
    let
      alone = systemOf [ other ];
      both = systemOf [
        other
        withPoise
      ];
    in
    {
      "${name}: evaluates" = evaluates both;
      "${name}: keeps its portals" = lib.subtractLists (portals both) (portals alone) == [ ];
      "${name}: keeps its portal settings" = both.xdg.portal.config == alone.xdg.portal.config;
      "${name}: both sessions" = lib.subtractLists (sessions both) (sessions alone ++ [ "poise" ]) == [ ];
      "${name}: keeps the default session" =
        both.services.displayManager.defaultSession == alone.services.displayManager.defaultSession;
    };

  alone = systemOf [ withPoise ];
  gdm = systemOf [
    withPoise
    { services.displayManager.gdm.enable = true; }
  ];
  pulse = systemOf [
    withPoise
    { services.pulseaudio.enable = true; }
  ];
  less = systemOf [
    withPoise
    {
      programs.poise = {
        portal.enable = false;
        extraPackages = [ ];
        extraConfig = "bindsym Mod4+b exec firefox";
      };
    }
  ];

  checks = lib.concatMapAttrs beside others // {
    "the overlay builds the same package" =
      (nixpkgs.legacyPackages.${system}.extend overlay).poise.drvPath == poise.drvPath;
    "alone: evaluates" = evaluates alone;
    "alone: no warnings" = alone.warnings == [ ];
    "alone: writes no config" = !(alone.environment.etc ? "poise/config.d/nixos.conf");
    "GDM starts Poise when there is nothing else" =
      evaluates gdm
      && gdm.services.displayManager.defaultSession == "poise"
      && gdm.services.displayManager.gdm.settings.daemon.FallbackSession == "poise";
    "PulseAudio keeps the sound, PipeWire the screen sharing" =
      evaluates pulse && pulse.services.pipewire.enable && !pulse.services.pipewire.pulse.enable;
    "without portals and programs" =
      evaluates less
      && !less.xdg.portal.enable
      && !(lib.any (p: lib.getName p == "foot") less.environment.systemPackages);
    "extraConfig is a file" =
      less.environment.etc."poise/config.d/nixos.conf".text == "bindsym Mod4+b exec firefox";
  };
  failed = lib.attrNames (lib.filterAttrs (_: ok: !ok) checks);
in
if failed == [ ] then
  nixpkgs.legacyPackages.${system}.runCommand "poise-module" { } ''
    echo "${toString (lib.length (lib.attrNames checks))} checks passed" | tee $out
  ''
else
  throw "nix/module.nix: ${lib.concatStringsSep "; " failed}"
