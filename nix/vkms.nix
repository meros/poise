# NixOS module: a virtual KMS card (vkms) for Poise's DRM tests (dev/run-vkms.sh), on its own udev
# seat so the running compositor on seat0 never sees it.
#
#   imports = [ poise.nixosModules.vkms ];
#   services.poise-vkms = { enable = true; owner = "meros"; };
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.poise-vkms;
  setup = pkgs.writeShellApplication {
    name = "poise-vkms-setup";
    runtimeInputs = with pkgs; [
      coreutils
      gnugrep
      kmod
      systemd
      util-linux
    ];
    # The script is checked by `bash -n` in the dev loop; shellcheck runs here.
    text = builtins.readFile ../dev/vkms-setup.sh;
  };
in
{
  options.services.poise-vkms = {
    enable = lib.mkEnableOption "a vkms card on its own udev seat for Poise DRM tests";
    seat = lib.mkOption {
      type = lib.types.str;
      default = "seat-vkms";
      description = "udev seat (ID_SEAT) of the vkms card; never seat0.";
    };
    group = lib.mkOption {
      type = lib.types.str;
      default = "video";
      description = "Group that may open the card (mode 0660).";
    };
    owner = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "User that owns the configfs instance (to toggle connector status).";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = cfg.seat != "seat0";
        message = "services.poise-vkms.seat must not be seat0: the running session would take the card.";
      }
    ];
    # Load without the default device: the instance is created by the service below, after the
    # udev rule is in place.
    boot.kernelModules = [ "vkms" ];
    boot.extraModprobeConfig = "options vkms create_default_dev=0 enable_cursor=1 enable_writeback=1";

    systemd.services.poise-vkms = {
      description = "vkms card for Poise DRM tests";
      wantedBy = [ "multi-user.target" ];
      after = [
        "systemd-udevd.service"
        "systemd-modules-load.service"
        "sys-kernel-config.mount"
      ];
      environment = {
        VKMS_SEAT = cfg.seat;
        VKMS_GROUP = cfg.group;
      }
      // lib.optionalAttrs (cfg.owner != null) { VKMS_OWNER = cfg.owner; };
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        ExecStart = lib.getExe setup;
        ExecStop = "${lib.getExe setup} --teardown";
      };
    };
  };
}
