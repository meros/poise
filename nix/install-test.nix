# A newcomer on NixOS, end to end in a VM: the system has only what docs/INSTALL.md says, and
# every step is a key press. Log in, see the first screen, open a terminal, start a program, lock
# and unlock, make a config, update, log out.
{ pkgs, module }:
let
  password = "correct horse";
in
pkgs.testers.nixosTest {
  name = "poise-install";
  # The test reads the screen.
  enableOCR = true;

  nodes.machine =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    let
      poise = config.programs.poise.package;
    in
    {
      # ---- docs/INSTALL.md ----
      imports = [ module ];
      programs.poise.enable = true;
      services.greetd = {
        enable = true;
        settings.default_session.command = "${pkgs.tuigreet}/bin/tuigreet --sessions ${config.services.displayManager.sessionData.desktops}/share/wayland-sessions";
      };

      # The system after `nix flake update poise`: another build of Poise, and nothing else.
      specialisation.updated.configuration.programs.poise.package = lib.mkForce (
        pkgs.runCommand "poise-updated" { inherit (poise) passthru; } ''
          cp -r ${poise} $out
        ''
      );

      # ---- The computer ----
      virtualisation.memorySize = 2048;
      virtualisation.qemu.options = [ "-vga none -device virtio-gpu-pci" ];
      users.users.alice = {
        isNormalUser = true;
        inherit password;
      };
    };

  testScript = ''
    import json

    # Each wait is for a condition. Its timeout only guards against a hang, on a computer that is
    # busy with other builds too.
    LONG = 600

    def user(cmd):
        return f"su - alice -c 'export XDG_RUNTIME_DIR=/run/user/1000; {cmd}'"

    def poise(cmd):
        # As a program in the session, which the user's manager has the environment of.
        return user(f"export $(systemctl --user show-environment | grep -E \"^(SWAYSOCK|WAYLAND_DISPLAY)=\"); {cmd}")

    def wait_for(what, ask, seconds=180):
        # Until `ask` gives (true, _). What it saw last is in the error.
        for _ in range(seconds):
            done, seen = ask()
            if done:
                return
            machine.sleep(1)
        machine.screenshot("failed")
        raise Exception(f"not {what}: {seen}")

    def launcher_has_keys():
        _, reply = machine.execute(poise("poisectl -r debug layers"))
        try:
            return json.loads(reply)["keyboard_focus_layer"] is not None, reply
        except (ValueError, KeyError, TypeError):
            return False, reply

    def is_locked():
        _, reply = machine.execute(poise("poise-host ctl status"))
        return '"locked": true' in reply, reply

    def is_unlocked():
        _, reply = machine.execute(poise("poise-host ctl status"))
        return '"locked": false' in reply, reply

    machine.wait_for_unit("greetd.service")

    with subtest("the login screen offers Poise, and a password starts it"):
        machine.wait_for_text("Username", timeout=LONG)
        machine.screenshot("1-login")
        machine.send_chars("alice\n")
        machine.wait_for_text("Password", timeout=LONG)
        machine.send_chars("${password}\n")
        machine.wait_until_succeeds(user("systemctl --user is-active graphical-session.target"), timeout=LONG)

    with subtest("the first screen says which keys there are"):
        machine.wait_for_text("Welcome to Poise", timeout=LONG)
        machine.screenshot("2-first-screen")

    with subtest("a key opens a terminal, and the note is gone"):
        machine.send_key("meta_l-ret")
        machine.wait_until_succeeds("pgrep -u alice -x foot", timeout=LONG)
        machine.wait_until_succeeds(poise("poisectl -t get_tree | grep -q foot"), timeout=LONG)
        machine.wait_until_succeeds("sleep 1; pgrep -u alice -P $(pgrep -u alice -x foot)", timeout=LONG)
        machine.send_chars("touch /tmp/typed\n")
        machine.wait_for_file("/tmp/typed", timeout=LONG)
        machine.screenshot("3-terminal")
        assert "Welcome to Poise" not in machine.get_screen_text()

    with subtest("the desktop portal has global shortcuts"):
        machine.wait_until_succeeds(user("busctl --user introspect org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop | grep org.freedesktop.portal.GlobalShortcuts"), timeout=LONG)
        # xdg-desktop-portal says so even when poise-portal does not run, so ask that one too.
        machine.wait_until_succeeds(user("busctl --user introspect org.freedesktop.impl.portal.desktop.poise /org/freedesktop/portal/desktop | grep org.freedesktop.impl.portal.GlobalShortcuts"), timeout=LONG)

    with subtest("a key opens the launcher"):
        machine.send_key("meta_l-d")
        machine.wait_until_succeeds("pgrep -u alice -x fuzzel", timeout=LONG)
        wait_for("typing into the launcher", launcher_has_keys)
        machine.screenshot("4-launcher")
        machine.send_key("esc")
        machine.wait_until_fails("pgrep -u alice -x fuzzel", timeout=LONG)

    with subtest("a key locks the screen, and only the password opens it"):
        machine.send_key("meta_l-ctrl-l")
        wait_for("locked", is_locked)
        # The lock screen has the keyboard once it has drawn.
        machine.sleep(2)
        machine.send_chars("wrong\n")
        machine.sleep(5)
        assert is_locked()[0], "a wrong password opened the lock"
        machine.screenshot("5-locked")
        machine.send_chars("${password}\n")
        wait_for("unlocked", is_unlocked)

    with subtest("an app can ask for a screen or a window to share"):
        kinds = machine.wait_until_succeeds(
            user("busctl --user get-property org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop org.freedesktop.portal.ScreenCast AvailableSourceTypes"),
            timeout=LONG,
        )
        assert kinds.split() == ["u", "3"], kinds

    with subtest("a config of one's own counts from the next reload"):
        machine.succeed(user("mkdir -p ~/.config/poise && poise --default-config > ~/.config/poise/config && echo gaps inner 20 >> ~/.config/poise/config"))
        machine.succeed(user("poise --check-config"))
        machine.send_key("meta_l-shift-c")
        machine.wait_until_succeeds(poise("poisectl -r -t get_config | grep -q \"gaps inner 20\""), timeout=LONG)

    with subtest("a report for a bug is one file"):
        report = machine.succeed(poise("poisectl report 2> /dev/null")).strip()
        # Not `grep -q`: it stops at the first match, and tar then fails to write the rest.
        machine.succeed(f"tar -tzf {report} | grep desktop.json")

    with subtest("an update of the system reaches the running session, and the terminal stays"):
        terminal = machine.succeed("pgrep -u alice -x foot").strip()
        before = json.loads(machine.succeed(poise("poise-host ctl status")))
        assert before["given"][0] == "/run/current-system/sw/bin/poise", before
        # What `nixos-rebuild switch` does with a system that is built.
        machine.succeed("/run/current-system/specialisation/updated/bin/switch-to-configuration test")
        machine.succeed(poise("poise-host ctl switch"))
        after = json.loads(machine.succeed(poise("poise-host ctl status")))
        assert "poise-updated" in after["command"][0], after
        assert after["previous"][0] == before["command"][0], after
        assert machine.succeed("pgrep -u alice -x foot").strip() == terminal
        machine.screenshot("6-updated")

    with subtest("a key logs out, and the login screen is back"):
        machine.send_key("meta_l-shift-e")
        machine.wait_until_fails("pgrep -u alice -f poise-host", timeout=LONG)
        machine.wait_for_text("Username", timeout=LONG)
  '';
}
