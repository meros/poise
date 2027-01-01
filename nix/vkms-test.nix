# A computer with virtual screens, for dev/run-vkms*.sh where there is no such card (GitHub's
# runners have KVM). dev/vkms-vm.sh builds Poise outside and starts this; the machine sees the same
# /nix/store, so the programs run in it as they are.
{ pkgs, module }:
pkgs.testers.runNixOSTest {
  name = "poise-vkms";

  nodes.machine = {
    imports = [ module ];
    services.poise-vkms = {
      enable = true;
      owner = "alice";
    };
    # vkms takes its screens from configfs since 6.19.
    boot.kernelPackages = pkgs.linuxPackages_latest;
    hardware.graphics.enable = true;
    # The devices that dev/run-vkms-hosted.sh and dev/devices/test.py make, on the seat of the virtual card.
    hardware.uinput.enable = true;
    services.udev.extraRules = ''
      SUBSYSTEM=="input", ATTRS{name}=="poise test *", TAG+="seat", ENV{ID_SEAT}="seat-vkms"
    '';
    environment.variables.VKMS_KEYBOARD = "1";
    environment.etc."libinput/plugins/10-poise-test.lua".source = ../dev/devices/plugin.lua;
    # dev/devices/logind.py takes devices away as root.
    security.sudo.wheelNeedsPassword = false;

    users.users.alice = {
      isNormalUser = true;
      uid = 1000;
      extraGroups = [
        "wheel"
        "video"
        "input"
        "uinput"
      ];
    };
    # What the scripts start. They skip a check when its program is missing, so the test below
    # looks for that.
    environment.systemPackages = with pkgs; [
      foot
      gammastep
      gnome-calculator
      grim
      jq
      python3
      swaylock
    ];
    fonts.packages = [ pkgs.dejavu_fonts ];
    environment.variables.POISE_LIBGLVND = "${pkgs.libglvnd}";

    virtualisation = {
      cores = 4;
      memorySize = 6144;
      sharedDirectories.poise = {
        source = "$POISE_SRC";
        target = "/poise";
      };
      sharedDirectories.out = {
        source = "$POISE_VM_OUT";
        target = "/out";
      };
    };
  };

  # dev/vkms-vm.sh writes /out/run.sh.
  testScript = ''
    machine.wait_for_unit("poise-vkms.service")
    machine.wait_for_unit("multi-user.target")
    status, _ = machine.execute("su - alice -c 'bash /out/run.sh' >&2", timeout=1500)
    # A pipe or a socket cannot be copied.
    machine.succeed("find /tmp/files -type p,s -delete")
    machine.copy_from_machine("/tmp/files", "")
    assert status == 0, f"it ended with {status}"
  '';
}
