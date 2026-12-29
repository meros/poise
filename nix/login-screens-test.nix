# A login through the login screens that people have, in a VM: only the module is turned on, and the
# account has another name and number than anybody who writes Poise.
#
# - gdm: Poise is the only session, and nothing is said about it. The keyboard is German.
# - sddm: beside sway, with that module's own settings, and a sway config that Poise reads.
#
# nix/install-test.nix does the same with greetd, and looks closer at the first steps in the session.
{
  pkgs,
  module,
  screen,
}:
let
  password = "hund";

  screens = {
    gdm = {
      machine.services.displayManager.gdm.enable = true;
      machine.services.xserver.xkb.layout = "de";
      logIn = ''
        machine.wait_until_succeeds("pgrep -f gnome-shell", timeout=LONG)
        # The text recognition does not read the name on its grey card.
        machine.wait_for_text("(?i)(karla|listed)", timeout=LONG)
        machine.sleep(3)
        machine.send_key("ret")
        machine.sleep(5)
      '';
      layout = "German";
      keys = {
        terminal = "meta_l-ret";
        lock = "meta_l-ctrl-l";
        leave = "meta_l-shift-e";
      };
    };
    sddm = {
      machine = {
        services.displayManager.sddm = {
          enable = true;
          wayland.enable = true;
        };
        services.displayManager.defaultSession = "poise";
        services.xserver.xkb.layout = "se";
        programs.sway.enable = true;
        systemd.tmpfiles.rules = [
          "d /home/karla/.config 0755 karla users"
          "d /home/karla/.config/sway 0755 karla users"
          "L+ /home/karla/.config/sway/config - - - - ${pkgs.writeText "sway-config" ''
            input type:keyboard xkb_layout fi
            bindsym Mod4+t exec foot
            bindsym Mod4+p exec swaylock -f
            bindsym Mod4+x exit
            include /etc/sway/config.d/*
          ''}"
        ];
      };
      logIn = ''
        machine.wait_for_text("(?i)(karla|password)", timeout=LONG)
        machine.sleep(3)
      '';
      layout = "Finnish";
      keys = {
        terminal = "meta_l-t";
        lock = "meta_l-p";
        leave = "meta_l-x";
      };
    };
  };
  this = screens.${screen};
in
pkgs.testers.nixosTest {
  name = "poise-login-${screen}";
  enableOCR = true;

  nodes.machine = {
    imports = [
      module
      this.machine
    ];
    programs.poise.enable = true;

    environment.systemPackages = [
      pkgs.jq
      pkgs.xterm
    ];
    virtualisation.memorySize = 3072;
    virtualisation.qemu.options = [ "-vga none -device virtio-gpu-pci" ];
    users.users.karla = {
      isNormalUser = true;
      uid = 1789;
      inherit password;
    };
  };

  testScript = ''
    LONG = 180

    def user(cmd):
        return f"su - karla -c 'export XDG_RUNTIME_DIR=/run/user/1789; {cmd}'"

    def poise(cmd):
        return user(f"export $(systemctl --user show-environment | grep -E \"^(SWAYSOCK|WAYLAND_DISPLAY)=\"); {cmd}")

    with subtest("the login screen starts Poise"):
        machine.wait_for_unit("display-manager.service")
        ${builtins.replaceStrings [ "\n" ] [ "\n    " ] this.logIn}
        machine.screenshot("1-login")
        machine.send_chars("${password}\n")
        machine.wait_until_succeeds(user("systemctl --user is-active poise-session.target graphical-session.target"), timeout=LONG)
        machine.wait_until_succeeds("pgrep -u karla -f \"poise-host --seat\"", timeout=LONG)
        machine.wait_until_succeeds(poise("poisectl debug dump") + " | jq -e '[.backend.gpus[].outputs[]] | length > 0 and all(.lit and .stats.frames_presented > 0)'", timeout=LONG)
        machine.screenshot("2-session")

    with subtest("the keyboard has the layout of the computer, or of the config"):
        inputs = machine.succeed(poise("poisectl -t get_inputs"))
        assert "${this.layout}" in inputs, inputs

    with subtest("programs for Wayland and for X11 start"):
        machine.send_key("${this.keys.terminal}")
        machine.wait_until_succeeds(poise("poisectl -t get_tree | grep -q foot"), timeout=LONG)
        machine.succeed(poise("poisectl exec xterm"))
        machine.wait_until_succeeds(poise("poisectl -t get_tree | grep -qi xterm"), timeout=LONG)
        machine.screenshot("3-programs")

    with subtest("the portals are there"):
        for portal in ["GlobalShortcuts", "ScreenCast", "Screenshot", "FileChooser"]:
            machine.wait_until_succeeds(user(f"busctl --user introspect org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop | grep org.freedesktop.portal.{portal}"), timeout=LONG)

    with subtest("the screen locks, and the password opens it"):
        machine.send_key("${this.keys.lock}")
        machine.wait_until_succeeds(poise("poise-host ctl status") + " | jq -e .locked", timeout=LONG)
        machine.sleep(3)
        machine.send_chars("${password}\n")
        machine.wait_until_succeeds(poise("poise-host ctl status") + " | jq -e '.locked | not'", timeout=LONG)

    with subtest("a log-out returns to the login screen"):
        machine.send_key("${this.keys.leave}")
        machine.wait_until_fails("pgrep -u karla -f \"poise-host --seat\"", timeout=LONG)
        machine.wait_for_text("(?i)(karla|listed|password)", timeout=LONG)
        machine.screenshot("4-back")

    with subtest("poise-session starts from a text console too"):
        machine.send_key("ctrl-alt-f3")
        machine.wait_until_tty_matches("3", "login: ", timeout=LONG)
        machine.send_chars("karla\n")
        machine.wait_until_tty_matches("3", "Password: ", timeout=LONG)
        machine.send_chars("${password}\n")
        machine.wait_until_tty_matches("3", "karla@", timeout=LONG)
        machine.send_chars("poise-session\n")
        machine.wait_until_succeeds("pgrep -u karla -f \"poise-host --seat\"", timeout=LONG)
        machine.wait_until_succeeds(poise("poisectl debug dump") + " | jq -e '[.backend.gpus[].outputs[]] | length > 0 and all(.lit and .stats.frames_presented > 0)'", timeout=LONG)
        machine.screenshot("5-console")
  '';
}
