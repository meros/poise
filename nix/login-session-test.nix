# Poise as a login session, end to end in a VM: greetd runs a session dispatcher that starts
# poise-session when ~/.config/poise/use-poise-session exists and sway otherwise (the setup in
# docs/DOGFOODING.md), with the startup line Home Manager writes into a sway config.
{ pkgs, poise }:
let
  # Home Manager's `wayland.windowManager.sway.systemd` startup line. Poise runs it too. It stops
  # only sway-session.target, which leaves a pinned graphical-session.target (see `portal` below)
  # up after a sway log-out.
  startupLine = ''exec "${pkgs.dbus}/bin/dbus-update-activation-environment --systemd DISPLAY WAYLAND_DISPLAY SWAYSOCK XDG_CURRENT_DESKTOP XDG_SESSION_TYPE XDG_SESSION_ID; systemctl --user reset-failed && systemctl --user start sway-session.target && swaymsg -mt subscribe '[]' || true && systemctl --user stop sway-session.target"'';

  dispatch = pkgs.writeShellScript "session-dispatch" ''
    if [ -e "$HOME/.config/poise/use-poise-session" ] \
      && command -v poise-session >/dev/null; then
      exec ${pkgs.systemd}/bin/systemd-cat -t poise-session poise-session
    fi
    exec ${pkgs.systemd}/bin/systemd-cat -t sway sway
  '';

  probe = target: {
    description = "Probe wanted by ${target}";
    partOf = [ target ];
    after = [ target ];
    wantedBy = [ target ];
    serviceConfig.ExecStart = "${pkgs.coreutils}/bin/sleep infinity";
  };
in
pkgs.testers.runNixOSTest {
  name = "poise-login-session";

  nodes.machine = {
    virtualisation.memorySize = 2048;
    virtualisation.qemu.options = [ "-vga none -device virtio-gpu-pci" ];
    hardware.graphics.enable = true;
    programs.sway.enable = true;
    environment.systemPackages = [
      poise
      pkgs.jq
    ];

    users.users.alice = {
      isNormalUser = true;
      uid = 1000;
    };
    # logind stops a user's manager 10 s after their last session ends. Keep it, so the checks
    # after a log-out can still ask it, however slow the host is.
    services.logind.settings.Login.UserStopDelaySec = "infinity";
    systemd.tmpfiles.rules = [
      "d /home/alice/.config 0755 alice users"
      "d /home/alice/.config/sway 0755 alice users"
      "L+ /home/alice/.config/sway/config - - - - ${pkgs.writeText "sway-config" ''
        bindsym Mod4+1 workspace number 1
        ${startupLine}
      ''}"
    ];

    systemd.user.targets.sway-session = {
      bindsTo = [ "graphical-session.target" ];
      wants = [ "graphical-session-pre.target" ];
      after = [ "graphical-session-pre.target" ];
    };
    systemd.user.services.probe-sway = probe "sway-session.target";
    systemd.user.services.probe-graphical = probe "graphical-session.target";
    # Like xdg-desktop-portal.service: `Requisite=` on graphical-session.target, which keeps that
    # StopWhenUnneeded target up for as long as it runs. Only an explicit stop ends the target, and
    # with it the PartOf services that hold the old login's XDG_SESSION_ID (a polkit agent).
    systemd.user.services.portal = {
      description = "Pins graphical-session.target like xdg-desktop-portal";
      partOf = [ "graphical-session.target" ];
      requisite = [ "graphical-session.target" ];
      after = [ "graphical-session.target" ];
      wantedBy = [ "graphical-session.target" ];
      serviceConfig.ExecStart = "${pkgs.coreutils}/bin/sleep infinity";
    };
    # Records the XDG_SESSION_ID it started with, as a polkit agent reads it to register.
    systemd.user.services.probe-session-id = {
      description = "Records the login session a graphical-session.target service sees";
      partOf = [ "graphical-session.target" ];
      after = [ "graphical-session.target" ];
      wantedBy = [ "graphical-session.target" ];
      script = ''
        echo "$XDG_SESSION_ID" > "$XDG_RUNTIME_DIR/probe-session-id"
        exec ${pkgs.coreutils}/bin/sleep infinity
      '';
    };

    # initial_session logs alice in once per boot; afterwards greetd shows the greeter.
    services.greetd = {
      enable = true;
      settings.initial_session = {
        command = "${dispatch}";
        user = "alice";
      };
      settings.default_session = {
        command = "${pkgs.writeShellScript "fake-greeter" "exec sleep infinity"}";
        user = "greeter";
      };
    };
  };

  testScript = ''
    flag = "/home/alice/.config/poise/use-poise-session"

    # Every wait below waits for a condition; its timeout only guards against a hang. The VM
    # boots and logs in far slower when `nix flake check` shares the host with other builds,
    # so the guards are generous: a healthy run never comes near them.
    def guard(seconds):
        return seconds * 5

    def user(cmd):
        return f"su - alice -c 'XDG_RUNTIME_DIR=/run/user/1000 {cmd}'"

    def login():
        machine.succeed("systemctl stop greetd; rm -f /run/greetd.run; systemctl start greetd")

    def manager_env():
        return machine.succeed(user("systemctl --user show-environment"))

    def session_up(compositor):
        for unit in ["sway-session.target", "probe-sway.service", "probe-graphical.service", "portal.service", "probe-session-id.service"]:
            machine.wait_until_succeeds(user(f"systemctl --user is-active {unit}"), timeout=guard(120))
        machine.succeed(f"pgrep -u alice -f '{compositor}'")
        env = manager_env()
        assert "WAYLAND_DISPLAY=" in env and "SWAYSOCK=" in env, env
        assert "XDG_SESSION_ID=" in env, env
        # Session services started for this login, not left over from the one before.
        session = machine.succeed("loginctl show-user alice -P Display").strip()
        assert f"XDG_SESSION_ID={session}\n" in env, (session, env)
        # The probe writes the file right after it starts; a stale one names the login before.
        status, _ = machine.execute(f"timeout {guard(10)} sh -c 'until grep -qx {session} /run/user/1000/probe-session-id; do sleep 1; done'")
        seen = machine.succeed("cat /run/user/1000/probe-session-id").strip()
        assert status == 0, f"a graphical-session.target service runs with session {seen!r}, the login is {session!r}"

    # The startup line ends the session once `swaymsg -mt subscribe '[]'` exits. swaymsg waits
    # SWAYMSG_TIMEOUT for the reply to its subscribe, then for events until the compositor exits.
    # Still running when SWAYMSG_TIMEOUT has passed on its own clock, it had its reply in time, so
    # the session outlives the startup line however slow the host is.
    SWAYMSG = "pgrep -u alice -x swaymsg"
    SWAYMSG_TIMEOUT = 3

    def startup_line_holds():
        machine.wait_until_succeeds(
            f"{SWAYMSG} || ! " + user("systemctl --user is-active -q sway-session.target"), timeout=guard(30)
        )
        while True:
            status, age = machine.execute(f"ps -o etimes= -p $({SWAYMSG})")
            assert status == 0, "swaymsg -mt subscribe has exited, so the startup line ended the session"
            if int(age) > SWAYMSG_TIMEOUT + 1:
                break
            machine.sleep(1)
        for unit in ["sway-session.target", "probe-sway.service"]:
            machine.succeed(user(f"systemctl --user is-active {unit}"))

    def session_down(compositor):
        machine.wait_until_succeeds("pgrep -u greeter sleep", timeout=guard(30))
        units = ["sway-session.target", "probe-sway.service"]
        # Poise stops graphical-session.target and its services. Home Manager's sway line does not,
        # and `portal` keeps it up: the next login's first Poise stops it (session_up checks that).
        if compositor != SWAY:
            units += ["graphical-session.target", "probe-graphical.service", "portal.service", "probe-session-id.service"]
        for unit in units:
            # Ask for the state: a failing `is-active` could also mean there is no manager to ask.
            machine.wait_until_succeeds(
                user(f"systemctl --user show -P ActiveState {unit}") + " | grep -qx inactive", timeout=guard(30)
            )

    def log_out(compositor):
        sock = [l for l in manager_env().splitlines() if l.startswith("SWAYSOCK=")][0]
        # sway closes the socket before it replies, so swaymsg's status says nothing.
        machine.execute(user(f"{sock} swaymsg exit"))
        machine.wait_until_fails(f"pgrep -u alice -f '{compositor}'", timeout=guard(30))
        session_down(compositor)

    SWAY = "bin/sway( |$)"
    POISE = "poise.* --drm"

    machine.wait_for_unit("multi-user.target")

    with subtest("without the flag file the session is sway"):
        session_up(SWAY)
        startup_line_holds()
        machine.fail(f"pgrep -u alice -f '{POISE}'")
        log_out(SWAY)

    with subtest("with the flag file the session is Poise"):
        machine.succeed(f"install -d -o alice -g users /home/alice/.config/poise && touch {flag}")
        login()
        session_up(POISE)
        startup_line_holds()
        machine.succeed(user("systemctl --user is-active poise-session.target"))
        assert "XDG_CURRENT_DESKTOP=poise:sway:wlroots" in manager_env()
        machine.screenshot("poise")

    with subtest("logging out of Poise returns to the greeter and stops the session units"):
        log_out(POISE)
        env = manager_env()
        assert "WAYLAND_DISPLAY=" not in env and "SWAYSOCK=" not in env, env

    with subtest("logging in to Poise again works"):
        login()
        session_up(POISE)
        log_out(POISE)

    with subtest("a Poise that dies returns to the greeter and stops the session units"):
        login()
        session_up(POISE)
        machine.succeed(f"pkill -KILL -u alice -f '{POISE}'")
        session_down(POISE)
        env = manager_env()
        assert "WAYLAND_DISPLAY=" not in env and "SWAYSOCK=" not in env, env

    with subtest("a terminated session script ends Poise and the session"):
        login()
        session_up(POISE)
        machine.succeed("pkill -TERM -u alice -f 'bin/poise-session$'")
        machine.wait_until_fails(f"pgrep -u alice -f '{POISE}'", timeout=guard(30))
        session_down(POISE)

    with subtest("removing the flag file restores sway"):
        machine.succeed(f"rm {flag}")
        login()
        session_up(SWAY)
        machine.fail(f"pgrep -u alice -f '{POISE}'")
        assert "XDG_CURRENT_DESKTOP=sway" in manager_env()
        log_out(SWAY)
  '';
}
