# A NixOS that starts from a USB stick, logs in to Poise and asks what works (docs/USB_IMAGE.md).
# dev/usb-image/build.sh builds it. It is not an output of the flake: it holds NVIDIA's driver, which is
# not free software, and takes far longer than anything that `nix flake check` should do.
{
  # Two flakes of Poise: the commit to try, and the one to go back to.
  try,
  main,
  # Their short commits, for the boot menu and the report.
  tryRev,
  mainRev,
  system ? "x86_64-linux",
}:
let
  nixpkgs = main.inputs.nixpkgs;
  inherit (nixpkgs) lib;
  builds = {
    try = try.packages.${system}.poise;
    main = main.packages.${system}.poise;
  };
  # The test client. A main from before it is fine too.
  fussy = main.packages.${system}.fussy or null;

  image =
    { config, pkgs, ... }:
    let
      inherit (config.live) build;
      live = pkgs.callPackage ./programs.nix {
        inherit builds fussy;
        tryName = "${tryRev}, to try";
        mainName = "${mainRev}, from main";
      };
      # Whoever gets the driver has to get its licence too.
      nvidiaLicence = pkgs.runCommand "NVIDIA-LICENSE.txt" { nativeBuildInputs = [ pkgs.libarchive ]; } ''
        src=${config.hardware.nvidia.package.src}
        tail -n +$(sed 's/^skip=//; t; d' $src) $src | bsdtar -xOf - ./LICENSE > $out
        grep -q NVIDIA $out
      '';
      # A name of its own for the partition that this system runs from. A CD drive has no partitions.
      ownPartition = ''
        SUBSYSTEM=="block", ENV{DEVTYPE}=="partition", ENV{ID_FS_LABEL}=="${config.isoImage.volumeID}", SYMLINK+="poise-usb"
        SUBSYSTEM=="block", KERNEL=="sr*|dm-*", ENV{ID_FS_LABEL}=="${config.isoImage.volumeID}", SYMLINK+="poise-usb"
      '';
    in
    {
      imports = [
        "${nixpkgs}/nixos/modules/installer/cd-dvd/iso-image.nix"
        main.nixosModules.default
      ];

      options.live.build = lib.mkOption {
        type = lib.types.enum [
          "try"
          "main"
        ];
        default = "try";
        description = "Which of the two Poises this entry of the boot menu starts.";
      };

      config = {
        nixpkgs.hostPlatform = system;
        # The NVIDIA driver, and nothing else.
        nixpkgs.config.allowUnfreePredicate = pkg: lib.hasPrefix "nvidia-" (lib.getName pkg);

        # ---- The boot menu ----
        # The first entry starts by itself. An entry is called by these, one after the other.
        system.nixos.distroName = "Poise";
        system.nixos.label = if build == "try" then tryRev else mainRev;
        isoImage.appendToMenuLabel = lib.mkDefault " to try (NVIDIA, AMD, Intel)";
        boot.loader.timeout = lib.mkForce 15;
        specialisation = {
          "1-main".configuration = {
            live.build = "main";
            isoImage.appendToMenuLabel = " from main, the way back (NVIDIA, AMD, Intel)";
          };
          "2-older-nvidia".configuration = {
            services.xserver.videoDrivers = lib.mkForce [ "modesetting" ];
            isoImage.appendToMenuLabel = " to try, for older NVIDIA cards (nouveau)";
          };
        };

        image.baseName = lib.mkForce "poise-usb";
        isoImage.volumeID = "POISE_USB";
        isoImage.makeEfiBootable = true;
        # The layout of NixOS' own images, which Rufus and etcher know.
        isoImage.makeBiosBootable = true;
        isoImage.makeUsbBootable = true;
        isoImage.contents = [
          {
            source = nvidiaLicence;
            target = "/NVIDIA-LICENSE.txt";
          }
        ];
        isoImage.squashfsCompression = "zstd -Xcompression-level 15";

        # ---- Graphics ----
        # The newest kernel, for the newest AMD and Intel cards.
        boot.kernelPackages = pkgs.linuxPackages_latest;
        hardware.enableAllHardware = true;
        hardware.enableRedistributableFirmware = true;
        hardware.graphics.enable = true;
        services.xserver.videoDrivers = [
          "modesetting"
          "nvidia"
        ];
        hardware.nvidia = {
          open = true;
          modesetting.enable = true;
          # Keeps what is on the card over a sleep.
          powerManagement.enable = true;
          nvidiaSettings = false;
        };

        # ---- Nothing on the computer changes ----
        # Every disk but the stick is read-only from the start, for root too, and so is one that is
        # plugged in later. Nothing mounts one: there is no udisks, and nobody can become root.
        systemd.services.live-protect-disks = {
          description = "Make every disk but the stick read-only";
          wantedBy = [ "sysinit.target" ];
          before = [ "sysinit.target" ];
          after = [
            "local-fs.target"
            "systemd-udevd.service"
          ];
          unitConfig.DefaultDependencies = false;
          serviceConfig = {
            Type = "oneshot";
            RemainAfterExit = true;
            ExecStart = "${live}/bin/live-protect-disks";
          };
        };
        services.udev.extraRules = ''
          ${ownPartition}
          ACTION=="add", SUBSYSTEM=="block", ENV{DEVTYPE}=="disk", RUN+="${live}/bin/live-protect-disks %k"
        '';
        services.udisks2.enable = lib.mkForce false;
        security.sudo.enable = false;
        swapDevices = lib.mkForce [ ];
        # These would start arrays and caches that they find, and write to them.
        boot.swraid.enable = false;
        boot.bcache.enable = false;
        services.lvm.enable = false;
        boot.kernelParams = [
          # Do not wake a Linux that sleeps on a disk of this computer.
          "noresume"
          # Do not look for partitions to mount.
          "systemd.gpt_auto=0"
          "rd.systemd.gpt_auto=0"
          # A crash of the kernel is not written into the computer's firmware.
          "efi_pstore.pstore_disable=1"
        ];
        # The kernel sets the computer's clock once the time comes from the network, and Windows keeps
        # local time in it.
        services.timesyncd.enable = false;

        # ---- The session ----
        networking.hostName = "poise";
        networking.networkmanager.enable = true;
        users.users.live = {
          isNormalUser = true;
          description = "Poise";
          # No password: there is no way in but this computer's keyboard.
          initialHashedPassword = "";
          extraGroups = [
            "networkmanager"
            # For the report.
            "systemd-journal"
          ];
        };
        services.getty.autologinUser = "live";
        services.getty.greetingLine = lib.mkForce "";
        services.getty.helpLine = lib.mkForce "";
        # The first console starts Poise. The others say what one can type.
        environment.interactiveShellInit = ''
          if [ -z "''${LIVE_SHELL:-}" ]; then
            export LIVE_SHELL=1
            ${live}/bin/live-console
          fi
        '';
        environment.sessionVariables.LIVE_BUILD = build;

        programs.poise = {
          enable = true;
          package = builds.${build};
          extraPackages = with pkgs; [
            brightnessctl
            firefox
            foot
            fuzzel
            grim
            live
            mako
            slurp
            thunar
            waybar
            wl-clipboard
          ];
        };
        environment.etc."xdg/waybar/config.jsonc".source = ./waybar/config.jsonc;
        environment.etc."xdg/waybar/style.css".source = ./waybar/style.css;
        environment.etc."poise/config.d/live.conf".source = ./live.conf;
        fonts.packages = [ pkgs.inter ];

        # The whole stick has the same label as its first partition, and by-label is the one that came
        # last. With the whole stick mounted, the kernel refuses the partition for the report.
        boot.initrd.services.udev.rules = ownPartition;
        # All of it, because the module for ISO files overrides the whole entry too.
        fileSystems."/iso" = lib.mkForce {
          device = "/dev/poise-usb";
          fsType = "iso9660";
          neededForBoot = true;
          noCheck = true;
        };

        # ---- The report ----
        # The last partition of the stick, which build.sh adds behind the image. It is mounted only
        # while something looks at it, so that the stick can be pulled out.
        fileSystems."/report" = {
          device = "/dev/disk/by-label/POISEREPORT";
          fsType = "vfat";
          options = [
            "nofail"
            "noauto"
            "x-systemd.automount"
            "x-systemd.idle-timeout=2s"
            "x-systemd.device-timeout=5s"
            "uid=live"
            "umask=077"
            "nodev"
            "nosuid"
            "noexec"
          ];
        };

        documentation.enable = false;
        system.stateVersion = config.system.nixos.release;
      };
    };
in
(lib.nixosSystem { modules = [ image ]; }).config.system.build.isoImage
